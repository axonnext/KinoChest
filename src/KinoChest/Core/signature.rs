//! Tells a video file from another kind of file that shares its extension (TypeScript's `.ts`,
//! PostScript's `.ps`, tracker music's `.mod`, Ogg audio's `.ogg`, a program's `.dat`) by its
//! first bytes: the signatures of the containers and streams that video is stored in.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Size of a probe window: enough for a transport stream's packets after a recorder's
/// header, or for the first page of every stream in an Ogg file.
const HEAD_BYTES: u64 = 16 * 1024;

/// Whether the file at `path` begins as a video does. A file that cannot be read is not taken
/// for one.
pub fn looks_like_video(path: &Path) -> bool {
    read_video_signature(path).unwrap_or(false)
}

/// An unreadable recording cannot be classified. Destructive callers must preserve that distinction.
pub fn read_video_signature(path: &Path) -> std::io::Result<bool> {
    let mut file = crate::Core::media_identity::read_options().open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::other(
            "The selected video is not a regular file.",
        ));
    }
    let (offset, head) = media_head(&mut file, meta.len())?;
    Ok(if offset == 0 {
        is_video_head(&head)
    } else {
        // An ID3 tag by itself is common in audio. Require transport packets.
        transport_layout(&head).is_some()
    })
}

/// ID3v2 stores the body length as four seven-bit digits. The size excludes
/// the ten-byte header and, in v2.4, the optional ten-byte footer.
fn id3_length(head: &[u8]) -> Option<u64> {
    let header = head.get(..10)?;
    if !header.starts_with(b"ID3") || header[4] == 0xff {
        return None;
    }
    let reserved = match header[3] {
        2 => 0x3f,
        3 => 0x1f,
        4 => 0x0f,
        _ => return None,
    };
    if header[5] & reserved != 0 || header[6..].iter().any(|&b| b >= 128) {
        return None;
    }
    let size = header[6..]
        .iter()
        .fold(0u64, |n, &b| (n << 7) | u64::from(b));
    let footer = if header[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + size + footer)
}

/// Skip leading ID3 metadata. Seek past large tags without allocating their
/// declared size and cap the work even for a long chain of tiny tags.
fn media_head<R: Read + Seek>(input: &mut R, len: u64) -> std::io::Result<(u64, Vec<u8>)> {
    let mut offset = 0;
    let mut head = vec![0; len.min(HEAD_BYTES) as usize];
    input.read_exact(&mut head)?;
    // Reuse this window for adjacent tags. Limit seeks on sparse files
    // with huge tags. An exhausted probe is inconclusive, never evidence
    // that a catalogued video was replaced by a non-video file.
    let mut cursor = 0;
    let mut windows = 1;
    while head[cursor..].starts_with(b"ID3") {
        let size = id3_length(&head[cursor..])
            .filter(|size| *size <= len - offset)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid or truncated ID3 tag",
                )
            })?;
        offset += size;
        cursor += size as usize;
        if cursor + 10 > head.len() {
            if windows >= 64 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "ID3 probe limit reached",
                ));
            }
            input.seek(SeekFrom::Start(offset))?;
            head.truncate((len - offset).min(HEAD_BYTES) as usize);
            input.read_exact(&mut head)?;
            cursor = 0;
            windows += 1;
        }
    }
    // Refill the entire probe window after the last tag.
    if cursor > 0 {
        input.seek(SeekFrom::Start(offset))?;
        head.truncate((len - offset).min(HEAD_BYTES) as usize);
        input.read_exact(&mut head)?;
    }
    Ok((offset, head))
}

/// Whether `head`, a file's first bytes, begins as a video container or stream does.
pub fn is_video_head(head: &[u8]) -> bool {
    iso_media(head)
        || matroska(head)
        || riff_video(head)
        || asf(head)
        || flv(head)
        || realmedia(head)
        || program_stream(head)
        || transport_layout(head).is_some()
        || ogg_video(head)
        || dv(head)
        || annex_b(head)
        || dirac(head)
        || iff_animation(head)
        || other_magic(head)
}

fn is_plain_text(head: &[u8]) -> bool {
    // The bounded probe may end partway through a UTF-8 character.
    // Ignore only that incomplete tail, never malformed bytes in the text.
    std::str::from_utf8(head)
        .or_else(|error| {
            if error.error_len().is_none() && head.len() == HEAD_BYTES as usize {
                std::str::from_utf8(&head[..error.valid_up_to()])
            } else {
                Err(error)
            }
        })
        .is_ok_and(|text| text.chars().all(|c| !c.is_control() || c.is_whitespace()))
}

/// MP4, QuickTime, 3GP and the rest of ISO base media: a box named `ftyp` first (but not that
/// of a picture or of sound alone), or the boxes an older QuickTime movie begins with.
fn iso_media(head: &[u8]) -> bool {
    /// The brands of a still picture (HEIF, AVIF, JPEG 2000, a camera's raw photo) or of sound
    /// alone (iTunes' audio).
    const NOT_VIDEO: &[&[u8; 4]] = &[
        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1", b"miaf", b"avif",
        b"avis", b"jp2 ", b"jpx ", b"jpm ", b"crx ", b"M4A ", b"M4B ", b"M4P ", b"M4R ",
    ];
    // Walk complete padding boxes until a real movie box or a file type appears.
    let mut rest = head;
    while let Some(header) = rest.get(..8) {
        let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let (size, start) = if size == 1 {
            let Some(extended) = rest.get(8..16) else {
                return false;
            };
            (
                u64::from_be_bytes(extended.try_into().expect("eight bytes")),
                16usize,
            )
        } else {
            (u64::from(size), 8)
        };
        if size < start as u64 && !(size == 0 && start == 8) {
            return false;
        }
        match &header[4..8] {
            b"ftyp" => {
                let Some(fields) = rest.get(start..start + 8) else {
                    return false;
                };
                // TypeScript such as "let ftype = ..." can have a box
                // name at offset four and an apparent multi-GB size.
                return size >= (start + 8) as u64
                    && !is_plain_text(rest)
                    && !NOT_VIDEO
                        .iter()
                        .any(|brand| &fields[..4] == brand.as_slice());
            }
            b"moov" | b"mdat" => return !is_plain_text(rest),
            b"free" | b"skip" | b"wide" | b"pnot" if size != 0 && size <= rest.len() as u64 => {
                rest = &rest[size as usize..];
            }
            _ => return false,
        }
    }
    false
}

/// Matroska and WebM: an EBML header.
fn matroska(head: &[u8]) -> bool {
    head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
}

/// AVI (and AVI's later parts, and AMV), in RIFF or in On2's variant of it.
fn riff_video(head: &[u8]) -> bool {
    head.len() >= 12
        && matches!(&head[0..4], b"RIFF" | b"ON2 ")
        && matches!(
            &head[8..12],
            b"AVI " | b"AVIX" | b"AVI\x19" | b"AMV " | b"ON2f"
        )
}

/// Windows Media (ASF): its header object's GUID.
pub(crate) const ASF_HEADER: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

fn asf(head: &[u8]) -> bool {
    head.starts_with(&ASF_HEADER)
}

/// Flash Video with a video track.
fn flv(head: &[u8]) -> bool {
    head.len() >= 5 && head.starts_with(b"FLV\x01") && head[4] & 0x01 != 0
}

/// RealMedia, and RealMedia HD.
fn realmedia(head: &[u8]) -> bool {
    head.starts_with(b".RMF") || head.starts_with(b".RMP")
}

/// The first start code can follow zero padding anywhere in the bounded
/// header. A start code embedded in unrelated data is not a signature.
fn after_start_code(head: &[u8]) -> Option<&[u8]> {
    let first = head.iter().position(|&byte| byte != 0)?;
    (first >= 2 && head[first] == 1).then(|| &head[first + 1..])
}

/// An MPEG program stream (DVD, Video CD, MPEG-1 and MPEG-2 files, camcorders' MOD) or MPEG
/// video on its own: after any zero bytes, a pack header (00 00 01 BA, with MPEG-1's or MPEG-2's
/// marker bits) or a video sequence header (00 00 01 B3, with a picture size, an aspect ratio, a
/// frame rate and a marker bit that make sense); or a Video CD track's RIFF CDXA file.
fn program_stream(head: &[u8]) -> bool {
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"CDXA" {
        return true;
    }
    let Some(payload) = after_start_code(head) else {
        return false;
    };
    match payload.first() {
        Some(0xBA) => payload
            .get(1)
            .is_some_and(|&next| next & 0xF1 == 0x21 || next & 0xC4 == 0x44),
        Some(0xB3) => match payload.get(1..8) {
            Some([w_hi, w_lo_h_hi, h_lo, aspect_rate, _, _, marker]) => {
                let width = (u16::from(*w_hi) << 4) | u16::from(w_lo_h_hi >> 4);
                let height = (u16::from(w_lo_h_hi & 0x0F) << 8) | u16::from(*h_lo);
                width > 0
                    && height > 0
                    && (1..=14).contains(&(aspect_rate >> 4))
                    && (1..=8).contains(&(aspect_rate & 0x0F))
                    && marker & 0x20 != 0
            }
            _ => false,
        },
        _ => false,
    }
}

/// An MPEG transport stream can follow up to 8 KiB of recorder metadata.
/// Return the first packet boundary and stride. The four-byte timestamp on
/// Blu-ray/AVCHD belongs to the packet, outside the 188 transport bytes.
pub(crate) fn transport_layout(head: &[u8]) -> Option<(usize, usize)> {
    const FIRST_WITHIN: usize = 8 * 1024;
    const AT_LEAST: usize = 4;
    if head.len() < AT_LEAST * 188 {
        return None;
    }
    for (sync, &byte) in head.iter().take(FIRST_WITHIN + 5).enumerate() {
        if byte != 0x47 {
            continue;
        }
        for (size, prefix) in [(188, 0), (192, 4), (204, 0)] {
            let Some(begin) = sync.checked_sub(prefix).filter(|&n| n <= FIRST_WITHIN) else {
                continue;
            };
            let packets = head[begin..].chunks_exact(size);
            // Fixed-width text can contain a repeating 'G'. Also reject
            // the reserved adaptation-field control (00).
            if packets.len() >= AT_LEAST
                && packets
                    .take(8)
                    .all(|p| p[prefix] == 0x47 && p[prefix + 3] & 0x30 != 0)
            {
                return (!is_plain_text(head)).then_some((begin, size));
            }
        }
    }
    None
}

/// Ogg with a video stream: among the first pages of its streams (which all come before any
/// other page), one that begins Theora, OGM's video, Dirac, Daala, or VP8.
fn ogg_video(head: &[u8]) -> bool {
    const VIDEO_STREAMS: &[&[u8]] = &[
        b"\x80theora",
        b"\x01video\0\0\0",
        b"BBCD\0",
        b"\x80daala",
        b"OVP80",
    ];
    let mut at = 0;
    while let Some(page) = head.get(at..) {
        // A page: "OggS", version 0, its flags (0x02 marks a stream's first page), then its
        // segment table at 26 and its data after the table.
        if page.len() < 27 || &page[0..4] != b"OggS" || page[4] != 0 || page[5] & 0x03 != 0x02 {
            return false;
        }
        let segments = usize::from(page[26]);
        let data = 27 + segments;
        let Some(table) = page.get(27..data) else {
            return false;
        };
        let length: usize = table.iter().map(|&segment| usize::from(segment)).sum();
        // Only the first packet identifies this stream. A segment shorter
        // than 255 bytes ends a packet, even when another follows on this page.
        let first = table
            .iter()
            .position(|&n| n < 255)
            .map_or(length, |i| i * 255 + usize::from(table[i]));
        let body = &page[data..(data + first).min(page.len())];
        if VIDEO_STREAMS.iter().any(|stream| body.starts_with(stream)) {
            return true;
        }
        at += data + length;
    }
    false
}

/// DV: the header block of a DIF sequence.
fn dv(head: &[u8]) -> bool {
    head.len() >= 4 && head[0..3] == [0x1F, 0x07, 0x00] && head[3] & 0x7F == 0x3F
}

/// H.264, H.265 or H.266 on its own (Annex B): a start code, then what such a stream begins
/// with: for H.264 an access unit delimiter or a sequence parameter set of a known profile, for
/// H.265 a video, sequence or picture parameter set, an access unit delimiter, or supplemental
/// data, and for H.266 an access unit delimiter, a video parameter set, or a sequence parameter
/// set, each with values the standard allows.
fn annex_b(head: &[u8]) -> bool {
    /// H.264's profiles, as a sequence parameter set names them.
    const PROFILES: &[u8] = &[
        44, 66, 77, 83, 86, 88, 100, 110, 118, 122, 128, 134, 135, 138, 139, 144, 244,
    ];
    let Some(nal) = after_start_code(head) else {
        return false;
    };
    match nal {
        // H.264: delimiter (type 9, its picture type then the stop bit).
        [0x09, next, ..] => next & 0x1F == 0x10,
        // H.264: sequence parameter set (type 7, referenced), and its profile.
        [0x27 | 0x47 | 0x67, profile, ..] => PROFILES.contains(profile),
        // H.265: parameter sets, delimiter, or supplemental data, layer 0, temporal id 1.
        [0x40 | 0x42 | 0x44 | 0x46 | 0x4E, 0x01, ..] => true,
        // H.266 (layer 0, temporal id 1): a delimiter (type 20: an IRAP flag, a picture type of
        // 0 to 2, then the stop bit), ...
        [0x00, 0xA1, next, ..] => next & 0x0F == 0x08 && (next >> 4) & 0x07 <= 2,
        // ... a video parameter set (type 14), whose identifier is never 0, ...
        [0x00, 0x71, next, ..] => next >> 4 != 0,
        // ... or a sequence parameter set (type 15): up to 7 temporal sublayers, and a coding
        // tree unit of 32, 64 or 128 pixels.
        [0x00, 0x79, _, next, ..] => next >> 5 != 7 && (next >> 1) & 0x03 <= 2,
        _ => false,
    }
}

/// Dirac on its own: a parse unit ("BBCD") that is a sequence header.
fn dirac(head: &[u8]) -> bool {
    head.starts_with(b"BBCD\0")
}

/// An Amiga IFF animation: a FORM of the type ANIM.
fn iff_animation(head: &[u8]) -> bool {
    head.len() >= 12 && &head[0..4] == b"FORM" && &head[8..12] == b"ANIM"
}

/// Formats known by a string at their start: NUT, ARMovie, SER (astronomy cameras' video), and
/// DirectShow Media.
fn other_magic(head: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"nut/multimedia container\0",
        b"ARMovie\n",
        b"LUCAM-RECORDER",
        b"DSMS",
    ];
    MAGIC.iter().any(|magic| head.starts_with(magic))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// An Ogg page: a stream's first (`first`), its serial number, and one packet.
    fn ogg_page(first: bool, serial: u32, packet: &[u8]) -> Vec<u8> {
        let mut page = b"OggS".to_vec();
        page.push(0);
        page.push(if first { 0x02 } else { 0x00 });
        page.extend_from_slice(&[0; 8]);
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.extend_from_slice(&[0; 4]);
        let mut segments = Vec::new();
        let mut left = packet.len();
        loop {
            let segment = left.min(255);
            segments.push(segment as u8);
            left -= segment;
            if segment < 255 {
                break;
            }
        }
        page.push(segments.len() as u8);
        page.extend_from_slice(&segments);
        page.extend_from_slice(packet);
        page
    }

    /// `count` transport stream packets of `size` bytes, after `header` bytes of something else.
    fn transport_packets(header: usize, size: usize, count: usize) -> Vec<u8> {
        let mut bytes = vec![0x55; header];
        for _ in 0..count {
            let mut packet = vec![0xFF; size];
            // Blu-ray's 192-byte packets carry their timestamp first.
            let sync = if size == 192 { 4 } else { 0 };
            packet[sync] = 0x47;
            bytes.extend_from_slice(&packet);
        }
        bytes
    }

    #[test]
    fn video_containers_are_told_by_their_first_bytes() {
        let mut mp4 = vec![0, 0, 0, 0x20];
        mp4.extend_from_slice(b"ftypisom\0\0\x02\0isomiso2avc1mp41");
        assert!(is_video_head(&mp4));
        // An older QuickTime movie: padding, then its data.
        let mut quicktime = vec![0, 0, 0, 8];
        quicktime.extend_from_slice(b"wide\0\x10\0\0mdat");
        assert!(is_video_head(&quicktime));
        // An Amiga IFF animation; a Unity animation clip, also `.anim`, is not one.
        assert!(is_video_head(b"FORM\0\0\x10\0ANIMFORM"));
        assert!(!is_video_head(
            b"%YAML 1.1\n--- !u!74 &7400000\nAnimationClip:\n"
        ));
        assert!(!is_video_head(b"FORM\0\0\x10\0ILBMBMHD"));
        assert!(is_video_head(&[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86]));
        assert!(is_video_head(b"RIFF\x10\0\0\0AVI LIST"));
        assert!(is_video_head(b"RIFF\x10\0\0\0AMV LIST"));
        assert!(is_video_head(&[
            0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62,
            0xCE, 0x6C, 0x00
        ]));
        assert!(is_video_head(b"FLV\x01\x05\0\0\0\x09"));
        assert!(is_video_head(b".RMF\0\0\0\x12\0\0"));
        assert!(is_video_head(b"nut/multimedia container\0\0"));
        assert!(is_video_head(b"ARMovie\nA film\n"));
        assert!(is_video_head(b"LUCAM-RECORDER\0\0"));
        assert!(is_video_head(b"DSMS\0\0"));
        assert!(is_video_head(&[0x1F, 0x07, 0x00, 0x3F, 0x78, 0x78]));
        assert!(is_video_head(&[0x1F, 0x07, 0x00, 0xBF, 0x78, 0x78]));
        assert!(is_video_head(b"BBCD\0\0\0\0\x18"));
    }

    #[test]
    fn mpeg_streams_are_told_by_their_start_codes() {
        // MPEG-2 and MPEG-1 pack headers, after zeros a recorder left.
        assert!(is_video_head(&[0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1]));
        assert!(is_video_head(&[
            0, 0, 0, 0, 0, 0, 1, 0xBA, 0x21, 0, 1, 0, 1
        ]));
        // MPEG-1 video on its own: 352 × 240, 4:3, 29.97 frames a second, then the marker bit.
        assert!(is_video_head(&[
            0, 0, 1, 0xB3, 0x16, 0x00, 0xF0, 0x24, 0x02, 0x71, 0xA0, 0, 0
        ]));
        // A Video CD track.
        assert!(is_video_head(b"RIFF\x10\0\0\0CDXAfmt "));
        // Transport streams: plain, Blu-ray's, with error correction, and after a recorder's
        // header of its own.
        assert!(is_video_head(&transport_packets(0, 188, 20)));
        assert!(is_video_head(&transport_packets(0, 192, 20)));
        assert!(is_video_head(&transport_packets(0, 204, 20)));
        assert!(is_video_head(&transport_packets(3_760, 188, 40)));
        // A short one, every packet a sync.
        assert!(is_video_head(&transport_packets(0, 188, 4)));
        assert!(!is_video_head(&transport_packets(0, 188, 3)));
        // Raw H.264 and H.265.
        assert!(is_video_head(&[0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x67]));
        assert!(is_video_head(&[0, 0, 0, 1, 0x67, 100, 0, 40]));
        assert!(is_video_head(&[0, 0, 1, 0x67, 66, 0xC0, 0x1E]));
        assert!(is_video_head(&[0, 0, 0, 1, 0x40, 0x01, 0x0C, 0x01]));
        assert!(is_video_head(&[0, 0, 0, 1, 0x46, 0x01, 0x10]));
        // Raw H.266: a delimiter (a picture of type 1), a video parameter set (number 1), and a
        // sequence parameter set (one sublayer, 4:2:0, 128-pixel coding tree units).
        assert!(is_video_head(&[0, 0, 0, 1, 0x00, 0xA1, 0x18, 0, 0, 0, 1]));
        assert!(is_video_head(&[0, 0, 0, 1, 0x00, 0x71, 0x10, 0x00]));
        assert!(is_video_head(&[0, 0, 1, 0x00, 0x79, 0x00, 0x0D, 0x00]));
        // What the standard does not allow: a picture type of 3, a parameter set numbered 0,
        // seven sublayers, a coding tree unit of 256 pixels.
        assert!(!is_video_head(&[0, 0, 0, 1, 0x00, 0xA1, 0x38, 0]));
        assert!(!is_video_head(&[0, 0, 0, 1, 0x00, 0x71, 0x00, 0x00]));
        assert!(!is_video_head(&[0, 0, 0, 1, 0x00, 0x79, 0x00, 0xED]));
        assert!(!is_video_head(&[0, 0, 0, 1, 0x00, 0x79, 0x00, 0x07]));
    }

    #[test]
    fn fixed_width_text_and_incomplete_packets_do_not_identify_a_recording() {
        for size in [188, 192, 204] {
            let source = format!(
                "Gallery.add('{}');\n",
                "a".repeat(size - "Gallery.add('');\n".len())
            );
            assert_eq!(source.len(), size);
            assert!(!is_video_head(source.repeat(12).as_bytes()));
            let mut packets = transport_packets(37, size, 4);
            assert!(is_video_head(&packets));
            packets.pop();
            assert!(!is_video_head(&packets));
            let mut reserved = transport_packets(0, size, 8);
            for packet in reserved.chunks_exact_mut(size) {
                packet[if size == 192 { 7 } else { 3 }] = 0;
            }
            assert!(!is_video_head(&reserved));
        }
    }

    #[test]
    fn annex_b_recognises_leading_zero_padding_only_before_the_first_start_code() {
        for tag in [&[0x67, 100, 0, 40], &[0x40, 1, 12, 1], &[0, 0x71, 0x10, 0]] {
            let mut padded = vec![0; 24];
            padded.extend_from_slice(&[0, 0, 0, 1]);
            padded.extend_from_slice(tag);
            assert!(is_video_head(&padded));
            padded[0] = 7;
            assert!(!is_video_head(&padded));
        }
    }

    #[test]
    fn iso_boxes_require_a_movie_after_padding_and_allow_extended_sizes() {
        assert!(is_video_head(b"\0\0\0\x08free\0\0\0\x10ftypisom\0\0\0\0"));
        assert!(is_video_head(
            b"\0\0\0\x01ftyp\0\0\0\0\0\0\0\x18isom\0\0\0\0"
        ));
        assert!(!is_video_head(b"\0\0\0\x08free\0\0\0\x08wide"));
        assert!(!is_video_head(b"\0\0\0\x10ftypisom"));
        assert!(!is_video_head(b"\0\0\0\x08free\0\0\0\x10ftypavif\0\0\0\0"));
    }

    #[test]
    fn ogg_identifiers_must_start_and_stay_in_the_first_packet() {
        let mut split = ogg_page(true, 1, b"OVP80");
        split[26] = 2;
        split[27] = 3;
        split.insert(28, 2);
        assert!(!is_video_head(&split));
        let mut continued = ogg_page(true, 1, b"OVP80");
        continued[5] |= 1;
        assert!(!is_video_head(&continued));
    }

    #[test]
    fn ogg_is_video_when_one_of_its_streams_is() {
        let theora = ogg_page(true, 1, b"\x80theora\x03\x02\x01\0\x14\0\x0f");
        assert!(is_video_head(&theora));
        // A skeleton first, then Theora and Vorbis.
        let mut muxed = ogg_page(true, 9, b"fishead\0\x03\0");
        muxed.extend(ogg_page(true, 1, b"\x80theora\x03\x02\x01"));
        muxed.extend(ogg_page(true, 2, b"\x01vorbis\0\0\0\0\x02"));
        assert!(is_video_head(&muxed));
        // OGM's video.
        assert!(is_video_head(&ogg_page(
            true,
            1,
            b"\x01video\0\0\0XVID\0\0\0\0"
        )));
        // Sound alone: Vorbis, Opus, FLAC; and Vorbis with Theora only after its first pages,
        // which cannot be.
        assert!(!is_video_head(&ogg_page(
            true,
            1,
            b"\x01vorbis\0\0\0\0\x02"
        )));
        assert!(!is_video_head(&ogg_page(true, 1, b"OpusHead\x01\x02")));
        assert!(!is_video_head(&ogg_page(true, 1, b"\x7fFLAC\x01\0")));
        let mut late = ogg_page(true, 1, b"\x01vorbis\0\0\0\0\x02");
        late.extend(ogg_page(false, 1, b"\x03vorbis"));
        late.extend(ogg_page(true, 2, b"\x80theora\x03\x02\x01"));
        assert!(!is_video_head(&late));
    }

    #[test]
    fn other_files_with_the_same_extensions_are_not_taken_for_video() {
        // `.ts`: TypeScript, and a Qt translation.
        let typescript =
            "import { Movie } from './movie';\n\nexport const GALLERY = 'G';\n".repeat(200);
        assert!(!is_video_head(typescript.as_bytes()));
        let qt_ts =
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE TS>\n<TS version=\"2.1\">";
        assert!(!is_video_head(qt_ts.as_bytes()));
        // `.tsv`: tab-separated values.
        assert!(!is_video_head(
            "Title\tYear\nGhost\t1990\n".repeat(400).as_bytes()
        ));
        // `.ps`: PostScript.
        assert!(!is_video_head(b"%!PS-Adobe-3.0\n%%Title: Poster\n"));
        // `.mod`: tracker music, named and not; one with no title, no first sample name, and a
        // first sample 0x01BA words long, which reads like a pack header but for its marker bits.
        let mut module = b"space debris".to_vec();
        module.resize(1080, 0);
        module.extend_from_slice(b"M.K.");
        assert!(!is_video_head(&module));
        let mut untitled = vec![0u8; 42];
        untitled.extend_from_slice(&[0x01, 0xBA, 0x00, 0x40, 0x00, 0x00, 0x01, 0xBA]);
        assert!(!is_video_head(&untitled));
        let mut untitled = vec![0u8; 42];
        untitled.extend_from_slice(&[0x01, 0xB3, 0x00, 0x40, 0x00, 0x00, 0x01, 0xB3]);
        assert!(!is_video_head(&untitled));
        // `.mp2`: MPEG audio.
        assert!(!is_video_head(&[0xFF, 0xFD, 0x94, 0x00, 0x44, 0x44]));
        // `.dif`: a spreadsheet.
        assert!(!is_video_head(b"TABLE\r\n0,1\r\n\"EXCEL\"\r\n"));
        // `.ser`: a Java object; `.psp`: a Paint Shop Pro picture; `.nut`: a Squirrel script;
        // `.dsm`: a tracker module.
        assert!(!is_video_head(&[0xAC, 0xED, 0x00, 0x05, 0x73, 0x72]));
        assert!(!is_video_head(b"Paint Shop Pro Image File\n\x1a\0\0\0\0\0"));
        assert!(!is_video_head(
            b"function main() {\n  print(\"hello\");\n}\n"
        ));
        assert!(!is_video_head(b"RIFF\x10\0\0\0DSMFSONG"));
        // `.dat`: a program's data, even one that begins with a count of 1.
        assert!(!is_video_head(&[0, 0, 0, 1, 6, 0, 0, 0, 0x2A, 0x10]));
        assert!(!is_video_head(&[0, 0, 0, 1, 0x67, 0x13, 0x37]));
        assert!(!is_video_head(b"[settings]\nvolume=7\n"));
        // MP4s that are a picture or sound alone; Flash Video with sound alone.
        let mut heic = vec![0, 0, 0, 0x18];
        heic.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
        assert!(!is_video_head(&heic));
        let mut m4a = vec![0, 0, 0, 0x20];
        m4a.extend_from_slice(b"ftypM4A \0\0\x02\0M4A mp42isom");
        assert!(!is_video_head(&m4a));
        assert!(!is_video_head(b"FLV\x01\x04\0\0\0\x09"));
        // Padding first, with nothing a movie begins with after it.
        let mut padded = vec![0, 0, 0, 8];
        padded.extend_from_slice(b"free\0\0\0\x10text");
        assert!(!is_video_head(&padded));
        // Empty and very short files.
        assert!(!is_video_head(&[]));
        assert!(!is_video_head(&[0x47]));
        assert!(!is_video_head(&[0, 0, 1]));
    }

    #[test]
    fn a_file_is_read_for_its_first_bytes_and_one_that_cannot_be_is_not_video() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kinochest-signature-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let recording = dir.join("Recording.ts");
        fs::write(&recording, transport_packets(0, 188, 200)).unwrap();
        assert!(looks_like_video(&recording));
        let source = dir.join("movie.ts");
        fs::write(&source, "export const movie = 1;\n").unwrap();
        assert!(!looks_like_video(&source));
        assert!(!looks_like_video(&dir.join("gone.ts")));
        // A folder is not read as a file.
        assert!(!looks_like_video(&dir));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn typescript_identifiers_at_offset_four_are_not_iso_movie_boxes() {
        for source in [
            "let ftype = 'video';\n",
            "var moov = findMovie();\n",
            "let mdata = 'metadata';\n",
        ] {
            assert!(!is_video_head(source.as_bytes()), "{source}");
        }
        // A real QuickTime data box can be much larger than the header we read.
        assert!(is_video_head(b"\x70\x20\x20\x20mdat\x00\xff"));
    }

    #[test]
    fn a_full_sector_of_zero_padding_can_precede_an_mpeg_program_stream() {
        for padding in [2048, 4096] {
            let mut head = vec![0; padding];
            head.extend_from_slice(&[0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1]);
            assert!(is_video_head(&head));
            head[1] = 2;
            assert!(!is_video_head(&head));
        }
    }

    #[test]
    fn a_split_utf8_character_at_the_probe_limit_does_not_turn_text_into_packets() {
        let mut text = "Gallery\t".to_owned();
        text.push_str(&"a".repeat(188 - text.len() - 1));
        text.push('\n');
        let mut data = text.repeat(HEAD_BYTES as usize / 188 + 1);
        let boundary = HEAD_BYTES as usize;
        data.replace_range(boundary - 1..boundary + 1, "é");
        assert!(!is_video_head(&data.as_bytes()[..boundary]));
        let mut binary = transport_packets(0, 188, boundary / 188 + 1);
        binary[boundary - 1] = 0xc3;
        assert!(is_video_head(&binary[..boundary]));
    }

    #[test]
    fn transport_header_limit_counts_complete_packets_including_timestamps() {
        for size in [188, 192, 204] {
            for start in [0, 8189, 8192] {
                let data = transport_packets(start, size, 8);
                assert_eq!(transport_layout(&data), Some((start, size)));
                assert!(is_video_head(&data));
            }
            assert_eq!(transport_layout(&transport_packets(8193, size, 8)), None);
        }
    }
}
