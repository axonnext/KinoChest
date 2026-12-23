//! Component depth from the uncompressed prefix of one VP8 or VP9 key frame.
//! Neither header signals a transfer characteristic. The VP9 range flag
//! distinguishes full and limited sample values, so leave dynamic range blank.

pub(super) fn picture_depth(codec: &str, prefix: &[u8]) -> Option<u32> {
    let depth = match codec {
        "VP8" => {
            // RFC 6386 §9.1. The frame tag is little-endian. The upper two
            // bits of each size field are scaling factors.
            let h = prefix.first_chunk::<10>()?;
            let tag = u32::from_le_bytes([h[0], h[1], h[2], 0]);
            if tag & 1 != 0
                || (tag >> 1) & 7 > 3
                || tag >> 5 == 0
                || h[3..6] != [0x9d, 0x01, 0x2a]
                || u16::from_le_bytes([h[6], h[7]]) & 0x3fff == 0
                || u16::from_le_bytes([h[8], h[9]]) & 0x3fff == 0
            {
                return None;
            }
            8
        }
        "VP9" => vp9_depth(prefix)?,
        _ => return None,
    };
    Some(depth)
}

fn vp9_depth(prefix: &[u8]) -> Option<u32> {
    let mut bit = 0;
    let mut read = |count: usize| -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | u32::from((prefix.get(bit / 8)? >> (7 - bit % 8)) & 1);
            bit += 1;
        }
        Some(value)
    };
    if read(2)? != 2 {
        return None;
    }
    // Profile bits arrive low bit first. Profile 3 adds a reserved zero,
    // shifting the sync code and all remaining fields by one bit.
    let profile = read(1)? | (read(1)? << 1);
    if profile == 3 && read(1)? != 0 {
        return None;
    }
    if read(2)? != 0 {
        return None; // show_existing_frame or inter frame
    }
    read(2)?; // show_frame, error_resilient_mode
    if read(24)? != 0x49_83_42 {
        return None;
    }
    let depth = if profile < 2 { 8 } else { 10 + 2 * read(1)? };
    match read(3)? {
        6 => return None, // reserved colour space
        7 => {
            // RGB requires profile 1 or 3, with a reserved zero.
            if profile & 1 == 0 || read(1)? != 0 {
                return None;
            }
        }
        _ => {
            read(1)?; // YUV range
            // Profiles 1 and 3 explicitly code subsampling, excluding 4:2:0.
            if profile & 1 != 0 && (read(2)? == 3 || read(1)? != 0) {
                return None;
            }
        }
    }
    read(32)?; // coded width and height, each minus one
    if read(1)? != 0 {
        read(32)?; // separate render size
    }
    Some(depth)
}

#[cfg(test)]
mod tests {
    use super::picture_depth;

    #[test]
    fn vp8_needs_a_complete_key_frame_header() {
        let frame = [0x50, 0x44, 0, 0x9d, 1, 0x2a, 160, 0, 96, 0];
        assert_eq!(picture_depth("VP8", &frame), Some(8));
        assert_eq!(picture_depth("VP9", &frame), None);
        assert_eq!(picture_depth("VP8", &frame[..9]), None);
        let mut empty = frame;
        empty[..3].fill(0);
        assert_eq!(picture_depth("VP8", &empty), None);
        for (pos, value) in [(0, 0x51), (0, 0x58), (3, 0), (6, 0), (8, 0)] {
            let mut invalid = frame;
            invalid[pos] = value;
            assert_eq!(picture_depth("VP8", &invalid), None);
        }
    }

    #[test]
    fn vp9_key_frame_depth_does_not_predict_transfer() {
        // libvpx test patterns. Include full-range BT.709, RGB, BT.2020
        // and the unaligned profile 3 sync code.
        for (bytes, depth) in [
            ([0x82, 0x49, 0x83, 0x42, 0x50, 9, 0xf0, 5, 0xf6, 6], 8),
            ([0xa2, 0x49, 0x83, 0x42, 0xe0, 9, 0xf0, 5, 0xf6, 6], 8),
            ([0x92, 0x49, 0x83, 0x42, 0x50, 4, 0xf8, 2, 0xfb, 3], 10),
            ([0x92, 0x49, 0x83, 0x42, 0xd0, 4, 0xf8, 2, 0xfb, 3], 12),
            ([0xb1, 0x24, 0xc1, 0xa1, 2, 0, 0x4f, 0x80, 0x2f, 0xb0], 10),
            (
                [0xb1, 0x24, 0xc1, 0xa1, 0x40, 0, 0x4f, 0x80, 0x2f, 0xb0],
                12,
            ),
        ] {
            assert_eq!(picture_depth("VP9", &bytes), Some(depth));
            assert_eq!(picture_depth("VP8", &bytes), None);
            let header_len = if bytes[0] == 0xb1 { 10 } else { 9 };
            for n in 0..header_len {
                assert_eq!(picture_depth("VP9", &bytes[..n]), None);
            }
        }
    }

    #[test]
    fn vp9_rejects_non_key_and_invalid_colour_headers() {
        let mut frame = [0x82, 0x49, 0x83, 0x42, 0, 9, 0xf0, 5, 0xf6];
        for (pos, value) in [(0, 2), (0, 0x8a), (0, 0x86), (1, 0), (4, 0xc0), (4, 0xe0)] {
            let mut invalid = frame;
            invalid[pos] = value;
            assert_eq!(picture_depth("VP9", &invalid), None);
        }
        frame[8] |= 8; // missing render size
        assert_eq!(picture_depth("VP9", &frame), None);
        let scaled = [frame.as_slice(), &[0, 0x13, 0xf0, 0x0b]].concat();
        assert_eq!(picture_depth("VP9", &scaled), Some(8));
        let mut profile_one = [0xa2, 0x49, 0x83, 0x42, 8, 1, 0x3e, 0, 0xbe];
        assert_eq!(picture_depth("VP9", &profile_one), Some(8));
        for invalid in [0x0c, 0x0a, 0xf0] {
            profile_one[4] = invalid;
            assert_eq!(picture_depth("VP9", &profile_one), None);
        }
        let reserved = [0xb9, 0x24, 0xc1, 0xa1, 2, 0, 0x4f, 0x80, 0x2f, 0xb0];
        assert_eq!(picture_depth("VP9", &reserved), None);
    }
}
