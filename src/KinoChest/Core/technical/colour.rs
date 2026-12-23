//! Read picture size, colour depth and transfer information from AVC and HEVC
//! parameter sets. Never scan compressed video frames.
pub(super) const MAX_CONFIG: usize = 16 * 1024;

pub(super) fn transfer(code: u64) -> &'static str {
    match code {
        16 => "PQ",
        18 => "HLG",
        1 | 4..=7 | 13..=15 => "SDR",
        _ => "",
    }
}

// A length-prefixed NAL unit must fit inside this decoder record.
fn unit<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (size, tail) = data.split_first_chunk::<2>()?;
    let (unit, rest) = tail.split_at_checked(usize::from(u16::from_be_bytes(*size)))?;
    *data = rest;
    Some(unit)
}

pub(super) fn from_config(codec: &str, config: &[u8]) -> Option<&'static str> {
    if config.len() > MAX_CONFIG || config.first() != Some(&1) {
        return None;
    }
    // Without reading frames we cannot select between contradictory sets.
    let mut result = None;
    let mut record = |range| {
        if result.is_some_and(|previous| previous != range) {
            return None;
        }
        result = Some(range);
        Some(())
    };
    match codec {
        "H.264" => {
            let mut data = config.get(6..)?;
            for _ in 0..(config[5] & 31) {
                record(avc_sps(unit(&mut data)?)?.vui.range()?)?;
            }
        }
        "H.265" => {
            let mut data = config.get(23..)?;
            for _ in 0..config[22] {
                let ([kind, hi, lo], tail) = data.split_first_chunk::<3>()?;
                data = tail;
                for _ in 0..u16::from_be_bytes([*hi, *lo]) {
                    let nal = unit(&mut data)?;
                    if kind & 63 == 33 {
                        record(hevc_sps(nal)?.vui.range()?)?;
                    }
                }
            }
        }
        _ => return None,
    }
    result
}

// In AVI and ASF, the video format can carry Annex B parameter sets
// instead of a length-prefixed record. Inspect only these header bytes.
pub(super) fn read_annex_b_header(data: &[u8], media: &mut super::Media) {
    if !matches!(media.video.as_str(), "H.264" | "H.265") || data.len() > MAX_CONFIG {
        return;
    }
    if let Some((depth, range)) = annex_b_parameters(&media.video, data) {
        media.depth = depth;
        media.range = range.unwrap_or_default().into();
    }
}

fn annex_b_parameters(codec: &str, data: &[u8]) -> Option<(u32, Option<&'static str>)> {
    let prefix = |bytes: &[u8]| bytes.windows(3).position(|p| p == [0, 0, 1]);
    let first = prefix(data)?;
    if data[..first].iter().any(|&v| v != 0) {
        return None;
    }
    let mut rest = &data[first + 3..];
    let mut info = None;
    let mut count = 0;
    loop {
        let end = prefix(rest).unwrap_or(rest.len());
        let nal = &rest[..end];
        let is_sps = match codec {
            "H.264" => nal.first()? & 31 == 7,
            "H.265" => (nal.first()? >> 1) & 63 == 33,
            _ => return None,
        };
        if is_sps {
            count += 1;
            if count > 31 {
                return None;
            }
            let (_, _, depth, range) = sequence_info(codec, nal)?;
            info = match info {
                Some((old, _)) if old != depth => return None,
                Some((_, prior)) if prior != range => Some((depth, None)),
                _ => Some((depth, range)),
            };
        }
        if end == rest.len() {
            return info;
        }
        rest = &rest[end + 3..];
    }
}

struct Sequence {
    width: u32,
    height: u32,
    depth: u32,
    vui: Bits,
}

// One NAL unit, including its header but without an Annex B start code.
// A missing transfer characteristic does not invalidate the dimensions.
pub(super) fn sequence_info(
    codec: &str,
    nal: &[u8],
) -> Option<(u32, u32, u32, Option<&'static str>)> {
    if nal.len() > MAX_CONFIG {
        return None;
    }
    let mut s = match codec {
        "H.264" => avc_sps(nal)?,
        "H.265" => hevc_sps(nal)?,
        _ => return None,
    };
    Some((s.width, s.height, s.depth, s.vui.range()))
}

struct Bits {
    bytes: Vec<u8>,
    pos: usize,
}

impl Bits {
    // The byte 03 after 00 00 protects a start-code pattern. Remove it
    // before reading the bit fields, but only for valid escape sequences.
    fn new(payload: &[u8]) -> Option<Self> {
        let mut bytes = Vec::with_capacity(payload.len());
        let mut zeros = 0;
        for (i, &byte) in payload.iter().enumerate() {
            if zeros == 2 && byte == 3 {
                if *payload.get(i + 1)? > 3 {
                    return None;
                }
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            bytes.push(byte);
        }
        Some(Self { bytes, pos: 0 })
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos = self.pos.checked_add(n)?;
        (self.pos <= self.bytes.len() * 8).then_some(())
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        let start = self.pos;
        self.skip(n)?;
        let mut value = 0;
        for i in start..self.pos {
            value = (value << 1) | u32::from((self.bytes[i / 8] >> (7 - i % 8)) & 1);
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.read(1)? != 0)
    }

    // Unsigned Exp-Golomb. Signed values have the same code length.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.read(zeros)?)
    }

    fn skip_codes(&mut self, count: u32) -> Option<()> {
        for _ in 0..count {
            self.ue()?;
        }
        Some(())
    }

    // AVC frame cropping and HEVC conformance windows use the same
    // chroma sampling grid. An AVC field pair doubles the vertical unit.
    fn cropped_size(
        &mut self,
        mut width: u32,
        mut height: u32,
        chroma: u32,
        fields: u32,
    ) -> Option<(u32, u32)> {
        if width > 1_000_000 || height > 1_000_000 {
            return None;
        }
        if self.flag()? {
            let (x, y) = match chroma {
                0 | 3 => (1, 1), // monochrome or 4:4:4
                1 => (2, 2),     // 4:2:0
                2 => (2, 1),     // 4:2:2
                _ => return None,
            };
            let horizontal = self.ue()?.checked_add(self.ue()?)?;
            let vertical = self.ue()?.checked_add(self.ue()?)?;
            width = width.checked_sub(horizontal.checked_mul(x)?)?;
            height = height.checked_sub(vertical.checked_mul(y * fields)?)?;
        }
        (width != 0 && height != 0).then_some((width, height))
    }

    fn range(&mut self) -> Option<&'static str> {
        self.vui_prefix().filter(|range| !range.is_empty())
    }

    // AVC and HEVC share this prefix of the video usability information.
    // An absent colour description can still be followed by AVC timing.
    fn vui_prefix(&mut self) -> Option<&'static str> {
        if !self.flag()? {
            return None;
        } // vui_parameters_present_flag
        if self.flag()? && self.read(8)? == 255 {
            self.skip(32)?;
        } // Extended_SAR
        if self.flag()? {
            self.skip(1)?;
        } // overscan
        if !self.flag()? {
            return Some("");
        } // video_signal_type_present_flag
        self.skip(4)?; // video format and full-range flag
        if !self.flag()? {
            return Some("");
        } // colour_description_present_flag
        self.skip(8)?; // primaries
        let range = transfer(self.read(8)?.into());
        self.skip(8)?; // matrix coefficients must also be present
        Some(range)
    }
}

// Require agreement across the sequence headers, even without a transfer
// characteristic. This reads only the small decoder record, never samples.
pub(super) fn avc_sps_depth(config: &[u8]) -> Option<u32> {
    let mut data = config.get(6..)?;
    let mut depth = None;
    for _ in 0..(config[5] & 31) {
        let nal = unit(&mut data)?;
        let bits = avc_sps(nal)?.depth;
        if nal[1] != config[1] || depth.is_some_and(|previous| previous != bits) {
            return None;
        }
        depth = Some(bits);
    }
    depth
}

// A progressive AVC frame normally spans two VUI clock ticks. This is
// only a candidate duration. The caller must corroborate it with timestamps.
pub(super) fn avc_nominal_ns(config: &[u8]) -> Option<u64> {
    if !(7..=MAX_CONFIG).contains(&config.len())
        || config[0] != 1
        || !matches!(config[4], 0xfc | 0xfd | 0xff)
        || config[5] >> 5 != 7
    {
        return None;
    }
    let mut data = &config[6..];
    let mut timing: Option<(u64, u64)> = None;
    for _ in 0..(config[5] & 31) {
        let nal = unit(&mut data)?;
        let mut b = parse_avc_sps(nal, true)?.vui;
        if nal[1] != config[1] || nal[0] & 0x60 == 0 {
            return None;
        }
        b.vui_prefix()?;
        if b.flag()? && (b.ue()? > 5 || b.ue()? > 5) {
            return None;
        } // chroma_loc_info_present_flag
        if !b.flag()? {
            return None;
        } // timing_info_present_flag
        let units = u64::from(b.read(32)?);
        let scale = u64::from(b.read(32)?);
        // Either fixed_frame_rate_flag is allowed. At least four more VUI
        // flags and the trailing stop bit must fit after it.
        b.skip(1 + 5)?;
        // Compare the exact ratios before rounding. Each factor fits in 32 bits.
        if units == 0 || scale == 0 || timing.is_some_and(|(u, s)| u * scale != units * s) {
            return None;
        }
        timing = Some((units, scale));
    }
    let (&count, mut pps) = data.split_first()?;
    for _ in 0..count {
        let nal = unit(&mut pps)?;
        if nal.len() < 2 || nal[0] & 0x9f != 8 || nal[0] & 0x60 == 0 {
            return None;
        }
    }
    let (units, scale) = timing?;
    let ns = (2_000_000_000 * units + scale / 2) / scale;
    (ns != 0).then_some(ns)
}

fn avc_sps(nal: &[u8]) -> Option<Sequence> {
    parse_avc_sps(nal, false)
}

fn parse_avc_sps(nal: &[u8], progressive_only: bool) -> Option<Sequence> {
    let (&header, payload) = nal.split_first()?;
    if header & 0x9f != 7 {
        return None;
    }
    let mut b = Bits::new(payload)?;
    let profile = b.read(8)?;
    b.skip(16)?; // constraints and level
    if b.ue()? > 31 {
        return None;
    }
    let mut depth = 8;
    let mut chroma = 1; // 4:2:0 for Baseline, Main and Extended
    match profile {
        66 | 77 | 88 => {}
        44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244 => {
            chroma = b.ue()?;
            if chroma > 3 {
                return None;
            }
            if chroma == 3 {
                b.skip(1)?;
            }
            let luma = b.ue()?;
            if luma > 6 || b.ue()? > 6 {
                return None;
            }
            depth += luma;
            b.skip(1)?;
            if b.flag()? {
                for i in 0..if chroma == 3 { 12 } else { 8 } {
                    if !b.flag()? {
                        continue;
                    }
                    let mut scale = 8;
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        let code = i64::from(b.ue()?);
                        let delta = if code & 1 == 0 {
                            -code / 2
                        } else {
                            (code + 1) / 2
                        };
                        scale = (scale + delta).rem_euclid(256);
                        if scale == 0 {
                            break;
                        }
                    }
                }
            }
        }
        _ => return None,
    }
    if b.ue()? > 12 {
        return None;
    } // log2_max_frame_num_minus4
    match b.ue()? {
        // pic_order_cnt_type
        0 => b.skip_codes(1)?,
        1 => {
            b.skip(1)?;
            b.skip_codes(2)?;
            let count = b.ue()?;
            if count > 255 {
                return None;
            }
            b.skip_codes(count)?;
        }
        2 => {}
        _ => return None,
    }
    b.ue()?; // reference frames
    b.skip(1)?;
    let width = b.ue()?.checked_add(1)?.checked_mul(16)?;
    let map_rows = b.ue()?.checked_add(1)?;
    let fields = if b.flag()? {
        1
    } else if progressive_only {
        return None;
    } else {
        b.skip(1)?; // mb_adaptive_frame_field_flag
        2
    };
    let height = map_rows.checked_mul(16 * fields)?;
    b.skip(1)?; // direct_8x8_inference_flag
    let (width, height) = b.cropped_size(width, height, chroma, fields)?;
    // The SPS still needs its VUI presence flag and a trailing stop bit.
    (b.pos + 2 <= b.bytes.len() * 8).then_some(Sequence {
        width,
        height,
        depth,
        vui: b,
    })
}

fn hevc_sps(nal: &[u8]) -> Option<Sequence> {
    let (header, payload) = nal.split_first_chunk::<2>()?;
    if header[0] != 33 << 1 || header[1] != 1 {
        return None;
    } // base layer SPS
    let mut b = Bits::new(payload)?;
    b.skip(4)?;
    let layers = b.read(3)? as usize;
    if layers > 6 {
        return None;
    }
    b.skip(1 + 96)?; // nesting flag and general profile_tier_level
    if layers > 0 {
        let mut extra = 0;
        for _ in 0..layers {
            if b.flag()? {
                extra += 88;
            }
            if b.flag()? {
                extra += 8;
            }
        }
        b.skip(2 * (8 - layers) + extra)?;
    }
    if b.ue()? > 15 {
        return None;
    } // SPS id
    let chroma = b.ue()?;
    if chroma > 3 {
        return None;
    }
    if chroma == 3 {
        b.skip(1)?;
    }
    let width = b.ue()?;
    let height = b.ue()?;
    let (width, height) = b.cropped_size(width, height, chroma, 1)?;
    let luma = b.ue()?;
    if luma > 8 || b.ue()? > 8 {
        return None;
    }
    let order = b.ue()?;
    if order > 12 {
        return None;
    }
    let first = if b.flag()? { 0 } else { layers };
    for _ in first..=layers {
        b.skip_codes(3)?;
    }
    b.skip_codes(6)?; // coding and transform block sizes
    if b.flag()? && b.flag()? {
        for size_id in 0..4 {
            for _ in 0..if size_id == 3 { 2 } else { 6 } {
                if b.flag()? {
                    if size_id > 1 {
                        b.ue()?;
                    }
                    b.skip_codes(if size_id == 0 { 16 } else { 64 })?;
                } else {
                    b.ue()?;
                }
            }
        }
    }
    b.skip(2)?; // asymmetric motion partitioning and sample adaptive offset
    if b.flag()? {
        // PCM
        b.skip(8)?;
        b.skip_codes(2)?;
        b.skip(1)?;
    }
    skip_reference_sets(&mut b)?;
    if b.flag()? {
        // long-term references
        let count = b.ue()?;
        if count > 32 {
            return None;
        }
        b.skip((count * (order + 5)) as usize)?;
    }
    b.skip(2)?; // temporal motion vectors and intra smoothing
    // VUI and extension presence flags, then a trailing stop bit.
    (b.pos + 3 <= b.bytes.len() * 8).then_some(Sequence {
        width,
        height,
        depth: 8 + luma,
        vui: b,
    })
}

// SPS reference sets may predict from their immediate predecessor.
fn skip_reference_sets(b: &mut Bits) -> Option<()> {
    let sets = b.ue()?;
    if sets > 64 {
        return None;
    }
    let mut previous = 0;
    for i in 0..sets {
        let mut count = 0;
        if i > 0 && b.flag()? {
            b.skip(1)?;
            b.ue()?;
            for _ in 0..=previous {
                if b.flag()? || b.flag()? {
                    count += 1;
                }
            }
        } else {
            count = b.ue()?.checked_add(b.ue()?)?;
            if count > 16 {
                return None;
            }
            for _ in 0..count {
                b.ue()?;
                b.skip(1)?;
            }
        }
        if count > 16 {
            return None;
        }
        previous = count;
    }
    Some(())
}

// Decoder headers extracted from generated 128 × 72 test patterns.
// No encoded pictures are needed to exercise the parser.
#[cfg(test)]
pub(crate) mod samples {
    pub(crate) const AVC: &[u8] = &[
        0x01, 0x42, 0xc0, 0x0a, 0xff, 0xe1, 0x00, 0x1a, 0x67, 0x42, 0xc0, 0x0a, 0xda, 0x08, 0x2f,
        0xe5, 0xc0, 0x5a, 0x80, 0x80, 0x80, 0xa0, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x06,
        0x01, 0xe2, 0x44, 0xd4, 0x01, 0x00, 0x04, 0x68, 0xce, 0x0f, 0xc8,
    ];
    pub(super) const PQ: &[u8] = &[
        0x42, 0x01, 0x01, 0x02, 0x20, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x10, 0x20, 0x51, 0xf2, 0xb6, 0x59, 0x59, 0x52, 0x93, 0x0b, 0xc0,
        0x5a, 0x84, 0x88, 0x04, 0x82, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x30,
        0x10,
    ];
    pub(super) const HLG: &[u8] = &[
        0x42, 0x01, 0x01, 0x02, 0x20, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x10, 0x20, 0x51, 0xf2, 0xb6, 0x59, 0x59, 0x52, 0x93, 0x0b, 0xc0,
        0x5a, 0x84, 0x89, 0x04, 0x82, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x30,
        0x10,
    ];
    pub(super) const UNTAGGED: &[u8] = &[
        0x42, 0x01, 0x01, 0x02, 0x20, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x10, 0x20, 0x51, 0xf2, 0xb6, 0x59, 0x59, 0x52, 0x93, 0x0b, 0xc0,
        0x5a, 0x02, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x30, 0x10,
    ];
}

#[cfg(test)]
mod tests {
    use super::{samples::*, *};

    fn hvcc(sets: &[&[u8]]) -> Vec<u8> {
        let mut config = vec![0; 23];
        config[0] = 1;
        config[17] = 0xfa;
        config[22] = 1;
        config.extend([33, 0, sets.len() as u8]);
        for set in sets {
            config.extend((set.len() as u16).to_be_bytes());
            config.extend(*set);
        }
        config
    }

    #[test]
    fn reads_video_transfer_without_inferring_hdr_from_depth() {
        assert_eq!(from_config("H.264", AVC), Some("SDR"));
        assert_eq!(from_config("H.265", &hvcc(&[PQ])), Some("PQ"));
        assert_eq!(from_config("H.265", &hvcc(&[HLG])), Some("HLG"));
        assert_eq!(from_config("H.265", &hvcc(&[UNTAGGED])), None);
        assert_eq!(from_config("AV1", AVC), None);
    }

    #[test]
    fn disagreeing_parameter_sets_have_no_single_range() {
        assert_eq!(from_config("H.265", &hvcc(&[HLG, HLG])), Some("HLG"));
        assert_eq!(from_config("H.265", &hvcc(&[PQ, HLG])), None);
        assert_eq!(from_config("H.265", &hvcc(&[UNTAGGED, PQ])), None);
    }

    #[test]
    fn truncated_units_and_oversized_records_fail_closed() {
        let hevc = hvcc(&[PQ]);
        for n in 0..hevc.len() {
            assert_eq!(from_config("H.265", &hevc[..n]), None);
        }
        let end = 8 + usize::from(u16::from_be_bytes([AVC[6], AVC[7]]));
        for n in 0..end {
            assert_eq!(from_config("H.264", &AVC[..n]), None);
        }
        let mut avc = AVC.to_vec();
        avc.resize(MAX_CONFIG + 1, 0);
        assert_eq!(from_config("H.264", &avc), None);
        assert_eq!(from_config("H.265", &hvcc(&[&[0x42, 1, 0, 0, 3]])), None);
    }

    #[test]
    fn escape_bytes_and_variable_length_codes_are_bounded() {
        let mut b = Bits::new(&[0, 0, 3, 1, 0x80]).unwrap();
        assert_eq!(b.read(24), Some(1));
        assert_eq!(b.ue(), Some(0));
        assert_eq!(b.ue(), None);
        assert!(Bits::new(&[0, 0, 3, 4]).is_none());
        assert_eq!(Bits::new(&[0; 8]).unwrap().ue(), None);
        assert_eq!(Bits::new(&[0, 0, 0, 1]).unwrap().ue(), None);
    }

    // GStreamer H.264 configuration, 128 × 72 at 10 bits per component.
    // The sequence header carries the depth. No extension follows the PPS.
    const AVC10: &[u8] = &[
        0x01, 0x6e, 0x00, 0x0d, 0xff, 0xe1, 0x00, 0x1e, 0x67, 0x6e, 0x00, 0x0d, 0xa6, 0xcd, 0x94,
        0x20, 0xbf, 0x97, 0x01, 0x6a, 0x0c, 0x0c, 0x0d, 0x4a, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00,
        0x00, 0x03, 0x00, 0x61, 0x1e, 0x28, 0x53, 0x2c, 0x01, 0x00, 0x05, 0x68, 0xeb, 0xec, 0xb2,
        0x2c,
    ];

    // Progressive x264 at 25 fps, without a colour description or
    // fixed_frame_rate_flag set. The clock is one unit at a scale of 50.
    const AVC25: [u8; 42] = [
        1, 0x64, 0, 0x0c, 0xff, 0xe1, 0, 0x17, 0x67, 0x64, 0, 0x0c, 0xac, 0xb4, 8, 9, 0xd8, 8,
        0x80, 0, 0, 3, 0, 0x80, 0, 0, 0x19, 7, 0x8a, 0x15, 0x50, 1, 0, 4, 0x68, 0xef, 0x1f, 0x2c,
        0xfd, 0xf8, 0xf8, 0,
    ];

    #[test]
    fn avc_timing_is_independent_of_colour_and_fixed_rate_signalling() {
        assert_eq!(avc_nominal_ns(&AVC25), Some(40_000_000));
        assert_eq!(from_config("H.264", &AVC25), None);
        let mut fixed = AVC25;
        fixed[27] |= 0x40;
        assert_eq!(avc_nominal_ns(&fixed), Some(40_000_000));
        assert_eq!(avc_nominal_ns(AVC), Some(41_666_667));
        assert_eq!(avc_nominal_ns(AVC10), Some(41_666_667));
    }

    #[test]
    fn avc_timing_requires_complete_agreeing_parameter_sets() {
        let pair = |second: &[u8]| {
            let mut config = AVC25.to_vec();
            config[5] = 0xe2;
            config.splice(31..31, second[6..31].iter().copied());
            avc_nominal_ns(&config)
        };
        let mut second = AVC25;
        second[22..24].copy_from_slice(&[1, 0]); // two units
        second[26] = 50; // scale 100
        assert_eq!(pair(&second), Some(40_000_000));
        second[26] = 60;
        assert_eq!(pair(&second), None);
        for (pos, value) in [(8, 0x68), (18, 0), (23, 0), (26, 0)] {
            let mut invalid = AVC25;
            invalid[pos] = value;
            assert_eq!(pair(&invalid), None);
        }
        for n in 0..38 {
            assert_eq!(avc_nominal_ns(&AVC25[..n]), None);
        }
        let mut huge = AVC25.to_vec();
        huge.resize(MAX_CONFIG + 1, 0);
        assert_eq!(avc_nominal_ns(&huge), None);
    }

    #[test]
    fn avc_sequence_depth_is_independent_of_transfer_information() {
        use super::super::avc_depth;
        assert_eq!(avc_depth(AVC10), Some(10));
        assert_eq!(from_config("H.264", AVC10), Some("SDR"));
        let no_transfer = [
            0x01, 0x6e, 0x00, 0x0a, 0xff, 0xe1, 0x00, 0x18, 0x67, 0x6e, 0x00, 0x0a, 0xa6, 0xcb,
            0x41, 0x05, 0xfc, 0xb8, 0x08, 0x80, 0, 0, 3, 0, 0x80, 0, 0, 0x18, 0x07, 0x89, 0x13,
            0x50, 1, 0, 4, 0x68, 0xce, 4, 0x72,
        ];
        assert_eq!(avc_depth(&no_transfer), Some(10));
        assert_eq!(from_config("H.264", &no_transfer), None);
        assert_eq!(avc_depth(AVC), Some(8));
    }

    #[test]
    fn avc_depth_rejects_truncation_and_conflicting_sequence_parameters() {
        use super::super::avc_depth;
        for n in 0..AVC10.len() {
            assert_eq!(avc_depth(&AVC10[..n]), None, "prefix {n}");
        }
        let mut config = AVC10.to_vec();
        config[5] = 0xe2;
        config.splice(38..38, AVC10[6..38].iter().copied());
        assert_eq!(avc_depth(&config), Some(10));
        // A second valid sequence with a different luma depth at the same profile.
        config[44] = 0xa4;
        assert_eq!(avc_sps(&config[40..70]).map(|s| s.depth), Some(9));
        assert_eq!(avc_depth(&config), None);
        let mut partial = AVC10.to_vec();
        partial.extend([0xfd, 0xfa]);
        assert_eq!(avc_depth(&partial), None);
        partial.resize(MAX_CONFIG + 1, 0);
        assert_eq!(avc_depth(&partial), None);
    }

    #[test]
    fn windows_avc_headers_accept_both_start_codes_and_require_consistent_depth() {
        let mut sdr = vec![0, 0, 0, 1];
        sdr.extend(&AVC[8..34]);
        let mut ten = vec![0, 0, 1];
        ten.extend(&AVC10[8..38]);
        assert_eq!(annex_b_parameters("H.264", &sdr), Some((8, Some("SDR"))));
        assert_eq!(annex_b_parameters("H.264", &ten), Some((10, Some("SDR"))));
        assert_eq!(
            annex_b_parameters("H.264", &[sdr.clone(), ten].concat()),
            None
        );
        assert_eq!(annex_b_parameters("H.264", &sdr.repeat(32)), None);
        assert_eq!(annex_b_parameters("H.264", &sdr[..7]), None);
        assert_eq!(annex_b_parameters("H.264", &[vec![4], sdr].concat()), None);
        assert_eq!(annex_b_parameters("H.264", &[0, 0, 1, 0x68, 0, 1]), None);
    }

    #[test]
    fn transport_sequence_dimensions_do_not_depend_on_colour_tags() {
        assert_eq!(
            sequence_info("H.264", &AVC[8..34]),
            Some((128, 72, 8, Some("SDR")))
        );
        assert_eq!(
            sequence_info("H.264", &AVC10[8..38]),
            Some((128, 72, 10, Some("SDR")))
        );
        assert_eq!(sequence_info("H.265", PQ), Some((128, 72, 10, Some("PQ"))));
        assert_eq!(sequence_info("H.265", UNTAGGED), Some((128, 72, 10, None)));
    }

    #[test]
    fn sequence_cropping_respects_chroma_and_interlaced_field_pairs() {
        // Sequence headers from 4:2:2 interlaced AVC and 4:4:4 progressive HEVC.
        let interlaced = [
            0x67, 0x7a, 0x00, 0x15, 0xbc, 0xd9, 0x41, 0x43, 0x3d, 0x4f, 0x80, 0xb5, 0x01, 0x01,
            0x01, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x0c, 0x87, 0xc5, 0x0a, 0x65,
            0x80,
        ];
        let full_chroma = [
            0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e, 0x08, 0x00, 0x00, 0x03,
            0x00, 0x00, 0x3c, 0x90, 0x01, 0x41, 0x01, 0x73, 0x92, 0x6c, 0xb2, 0xb3, 0x49, 0x26,
            0x57, 0x80, 0xb5, 0x01, 0x01, 0x01, 0x04, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00,
            0x03, 0x00, 0x64, 0x20,
        ];
        assert_eq!(
            sequence_info("H.264", &interlaced),
            Some((318, 180, 8, Some("SDR")))
        );
        let mut config = vec![1, 0x7a, 0, 0x15, 0xff, 0xe1, 0, interlaced.len() as u8];
        config.extend(interlaced);
        config.push(0); // no PPS
        assert_eq!(avc_nominal_ns(&config), None);
        assert_eq!(
            sequence_info("H.265", &full_chroma),
            Some((317, 179, 8, Some("SDR")))
        );
    }

    #[test]
    fn malformed_sequence_units_and_impossible_crops_have_no_measurement() {
        for (codec, nal) in [
            ("H.264", PQ),
            ("H.265", &AVC[8..34]),
            ("AV1", PQ),
            ("H.265", &PQ[..23]),
            ("H.264", &AVC[8..13]),
        ] {
            assert!(sequence_info(codec, nal).is_none());
        }
        let mut large = PQ.to_vec();
        large.resize(MAX_CONFIG + 1, 0);
        assert!(sequence_info("H.265", &large).is_none());
        // A one-unit bottom crop in progressive 4:2:0 would leave no rows.
        assert_eq!(Bits::new(&[0xf4]).unwrap().cropped_size(16, 2, 1, 1), None);
        assert_eq!(Bits::new(&[0xf4]).unwrap().cropped_size(16, 1, 1, 1), None);
    }

    #[test]
    fn windows_hevc_headers_skip_unrelated_units_and_check_agreement() {
        let mut extra = vec![0, 0, 0, 1, 0x40, 1, 0x0c, 0, 0, 1];
        extra.extend(PQ);
        extra.extend([0, 0, 0, 1, 0x44, 1, 0xc1]);
        let mut media = super::super::Media {
            video: "H.265".into(),
            ..Default::default()
        };
        read_annex_b_header(&extra, &mut media);
        assert_eq!((media.depth, media.range.as_str()), (10, "PQ"));
        extra.extend([0, 0, 1]);
        extra.extend(HLG);
        assert_eq!(annex_b_parameters("H.265", &extra), Some((10, None)));
        assert_eq!(annex_b_parameters("H.264", &extra), None);
        assert_eq!(annex_b_parameters("H.265", &extra[..13]), None);
    }
}
