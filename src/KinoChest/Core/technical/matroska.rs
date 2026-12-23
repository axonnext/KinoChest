//! Read Matroska and WebM headers and indexed track statistics. Only
//! short recordings qualify for a complete video block measurement.
mod blocks;
mod stats;
mod vpx;
use super::{Media, avi, colour};
use std::io::{Read, Seek, SeekFrom};

const EBML: u32 = 0x1a45_dfa3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114d_9b74;
const INFO: u32 = 0x1549_a966;
const TRACKS: u32 = 0x1654_ae6b;
const TAGS: u32 = 0x1254_c367;
const CLUSTER: u32 = 0x1f43_b675;

// An ID includes its width bit. A size excludes that bit, and all ones in
// the remaining bits indicate an unknown length (e.g. a live Segment).
fn header(input: &mut impl Read) -> Option<(u32, Option<u64>)> {
    let mut id = [0; 4];
    input.read_exact(&mut id[..1]).ok()?;
    let n = id[0].leading_zeros() as usize + 1;
    input.read_exact(id.get_mut(1..n)?).ok()?;
    id.rotate_right(4 - n);
    let mut size = [0u8; 8];
    input.read_exact(&mut size[..1]).ok()?;
    let n = size[0].leading_zeros() as usize + 1;
    input.read_exact(size.get_mut(1..n)?).ok()?;
    size[0] ^= 1 << (8 - n);
    size.rotate_right(8 - n);
    let value = u64::from_be_bytes(size);
    Some((
        u32::from_be_bytes(id),
        (value != (1u64 << (7 * n)) - 1).then_some(value),
    ))
}

fn children(mut bytes: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (id, size) = header(&mut bytes)?;
        let (body, rest) = bytes.split_at_checked(usize::try_from(size?).ok()?)?;
        bytes = rest;
        Some((id, body))
    })
    .fuse()
}

fn get(bytes: &[u8], id: u32) -> Option<&[u8]> {
    children(bytes).find_map(|(key, data)| (key == id).then_some(data))
}

fn uint(bytes: &[u8], id: u32) -> Option<u64> {
    let data = get(bytes, id)?;
    if !(1..=8).contains(&data.len()) {
        return None;
    }
    Some(
        data.iter()
            .fold(0u64, |acc, &byte| (acc << 8) | u64::from(byte)),
    )
}

fn number(bytes: &[u8], id: u32, max: u32) -> u32 {
    uint(bytes, id)
        .filter(|x| *x <= u64::from(max))
        .unwrap_or(0) as u32
}

fn duration_ms(info: &[u8]) -> Option<u64> {
    let scale_ns = uint(info, 0x2ad7b1).unwrap_or(1_000_000);
    let data = get(info, 0x4489)?;
    let ticks = match data.len() {
        4 => f64::from(f32::from_be_bytes(data.try_into().ok()?)),
        8 => f64::from_be_bytes(data.try_into().ok()?),
        _ => return None,
    };
    let ms = (ticks * scale_ns as f64 / 1_000_000.).round();
    (1.0..u64::MAX as f64).contains(&ms).then_some(ms as u64)
}

// EBML strings can be padded with trailing zero bytes. An embedded NUL
// followed by other text must not turn an unknown ID into a known one.
fn unpad(mut data: &[u8]) -> &[u8] {
    while let Some(shorter) = data.strip_suffix(&[0]) {
        data = shorter;
    }
    data
}

fn vfw_codec(data: &[u8]) -> Option<&'static str> {
    // BITMAPINFOHEADER.biSize includes any extension. biBitCount is
    // packed pixel size, not the colour depth of a single component.
    let header = data.get(..40)?;
    let size = u32::from_le_bytes(header[..4].try_into().ok()?) as usize;
    if !(40..=data.len()).contains(&size) || header[12..14] != [1, 0] {
        return None;
    }
    let code = &header[16..20];
    (code != [0; 4]).then(|| avi::fourcc(code))
}

fn acm_format(data: &[u8]) -> Option<(&'static str, u32)> {
    // PCM can use a 16-byte WAVEFORMAT. If the extension length is
    // present, require the complete extension in this track's data.
    if data.len() != 16 {
        let extra = u16::from_le_bytes(data.get(16..18)?.try_into().ok()?);
        data.get(..18 + usize::from(extra))?;
    }
    avi::wave_format(data)
}

fn codec(id: &[u8]) -> &'static str {
    match id {
        b"V_MPEG4/MS/V3" => "Microsoft MPEG-4 v3",
        b"V_MPEG4/ISO/AVC" => "H.264",
        b"V_MPEGH/ISO/HEVC" => "H.265",
        b"V_MPEGI/ISO/VVC" => "H.266",
        b"V_AV1" => "AV1",
        b"V_VP9" => "VP9",
        b"V_VP8" => "VP8",
        b"V_MPEG2" => "MPEG-2",
        b"V_MPEG1" => "MPEG-1",
        b"V_MPEG4/ISO/ASP" | b"V_MPEG4/ISO/SP" | b"V_MPEG4/ISO/AP" => "MPEG-4 Part 2",
        b"V_FFV1" => "FFV1",
        b"V_PRORES" => "ProRes",
        b"V_THEORA" => "Theora",
        b"V_MJPEG" => "Motion JPEG",
        b"A_OPUS" => "Opus",
        b"A_VORBIS" => "Vorbis",
        b"A_AC3" | b"A_AC3/BSID9" | b"A_AC3/BSID10" => "AC-3",
        b"A_EAC3" => "E-AC-3",
        b"A_TRUEHD" => "TrueHD",
        b"A_WAVPACK4" => "WavPack",
        b"A_FLAC" => "FLAC",
        b"A_ALAC" => "ALAC",
        b"A_DTS" => "DTS",
        b"A_DTS/LOSSLESS" => "DTS-HD MA",
        b"A_DTS/EXPRESS" => "DTS Express",
        b"A_MPEG/L3" => "MP3",
        b"A_MPEG/L2" => "MP2",
        b"A_PCM/INT/LIT" | b"A_PCM/INT/BIG" | b"A_PCM/FLOAT/IEEE" => "PCM",
        b"A_AAC" | [b'A', b'_', b'A', b'A', b'C', b'/', ..] => "AAC",
        _ => "",
    }
}

// CodecPrivate can carry the luma precision even when Colour omits it.
fn precision(name: &str, data: &[u8]) -> Option<u32> {
    match name {
        "H.265" if data.len() >= 23 && data[0] == 1 && data[17] & 0xf8 == 0xf8 => {
            Some(8 + u32::from(data[17] & 7))
        }
        "AV1" if data.len() >= 4 && data[0] == 0x81 => match data[2] & 0x60 {
            0x60 => Some(12),
            0x40 => Some(10),
            0 => Some(8),
            _ => None,
        },
        "H.264" => super::avc_depth(data),
        _ => None,
    }
}

struct TagIndex {
    segment_start: u64,
    start: u64,
    size: u64,
}

impl TagIndex {
    // Some muxers store Tags after the picture data. Follow one direct
    // SeekHead entry when the leading tags lack a selected measurement.
    // Optional lookups share the header budget and cannot discard tracks.
    fn statistics<R: Read + Seek>(
        &self,
        file: &mut R,
        tail: std::ops::Range<u64>,
        budget: u64,
        uid: u64,
    ) -> Option<stats::Stats> {
        let remaining = budget.checked_sub(self.size)?;
        if tail.is_empty() || remaining == 0 {
            return None;
        }
        file.seek(SeekFrom::Start(self.start)).ok()?;
        let mut head = vec![0; self.size as usize];
        file.read_exact(&mut head).ok()?;
        let position = children(&head).find_map(|(id, seek)| {
            if id != 0x4dbb || get(seek, 0x53ab)? != TAGS.to_be_bytes() {
                return None;
            }
            let pos = self.segment_start.checked_add(uint(seek, 0x53ac)?)?;
            tail.contains(&pos).then_some(pos)
        })?;
        // A damaged offset can point inside a later video frame. For
        // short recordings verify it lies on a Segment child boundary.
        // Long recordings retain the direct indexed lookup.
        if position - tail.start <= blocks::MAX_AREA {
            let mut next = tail.start;
            for _ in 0..4096 {
                if next == position {
                    break;
                }
                file.seek(SeekFrom::Start(next)).ok()?;
                let mut window = file.take(position.checked_sub(next)?);
                let (_, size) = header(&mut window)?;
                next = (position - window.limit()).checked_add(size?)?;
            }
            if next != position {
                return None;
            }
        }
        file.seek(SeekFrom::Start(position)).ok()?;
        let mut bounded = file.take(tail.end - position);
        let (id, size) = header(&mut bounded)?;
        let size = size?;
        if id != TAGS || size > remaining || size > bounded.limit() {
            return None;
        }
        let mut body = vec![0; size as usize];
        bounded.read_exact(&mut body).ok()?;
        Some(stats::read(&body, uid))
    }
}

// A Dolby Vision BlockAdditionMapping belongs to one TrackEntry. Its
// configuration takes priority over the transfer of the base picture.
fn dolby_vision(track: &[u8]) -> bool {
    children(track).any(|(id, mapping)| {
        id == 0x41e4
            && matches!(get(mapping, 0x41e7), Some(b"dvcC" | b"dvvC" | b"dvwC"))
            && get(mapping, 0x41ed).is_some_and(|data| data.len() >= 4 && data[0] == 1)
    })
}

fn extract<'a>(tracks: &'a [u8], media: &mut Media) -> Option<&'a [u8]> {
    let mut selected = None;
    let mut has_default = false;
    for (_, track) in children(tracks).filter(|(id, _)| *id == 0xae).take(256) {
        if uint(track, 0xb9) == Some(0) {
            continue;
        }
        match uint(track, 0x83) {
            Some(1) if !has_default && get(track, 0xe0).is_some() => {
                let default = uint(track, 0x88) != Some(0);
                if default || selected.is_none() {
                    selected = Some(track);
                    has_default = default;
                }
            }
            Some(2) => {
                let channels = get(track, 0xe1).map_or(0, |audio| number(audio, 0x9f, 128));
                let id = unpad(get(track, 0x86).unwrap_or_default());
                if id == b"A_MS/ACM" {
                    let (name, fallback) =
                        get(track, 0x63a2).and_then(acm_format).unwrap_or_default();
                    let count = if channels == 0 && fallback <= 128 {
                        fallback
                    } else {
                        channels
                    };
                    media.add_audio(name, count);
                } else {
                    media.add_audio(codec(id), channels);
                }
            }
            _ => (),
        }
    }
    let track = selected?;
    let video = get(track, 0xe0)?;
    media.width = number(video, 0xb0, 1_000_000);
    media.height = number(video, 0xba, 1_000_000);
    let id = unpad(get(track, 0x86).unwrap_or_default());
    let mut private = get(track, 0x63a2);
    media.video = if id == b"V_MS/VFW/FOURCC" {
        // The wrapper itself is not a native AVC, HEVC or AV1 configuration.
        private.take().and_then(vfw_codec).unwrap_or_default()
    } else {
        codec(id)
    }
    .to_owned();
    let colour_info = get(video, 0x55b0);
    media.depth = colour_info.map_or(0, |info| number(info, 0x55b2, 64));
    if media.depth == 0 {
        media.depth = private
            .and_then(|data| precision(&media.video, data))
            .unwrap_or(0);
    }
    media.range = if dolby_vision(track) {
        "Dolby Vision"
    } else {
        match colour_info.and_then(|info| uint(info, 0x55ba)) {
            None | Some(0 | 2) => private
                .and_then(|data| colour::from_config(&media.video, data))
                .unwrap_or(""),
            Some(code) => colour::transfer(code),
        }
    }
    .to_owned();
    Some(track)
}

pub(super) fn probe<R: Read + Seek>(file: &mut R, len: u64) -> Option<Media> {
    let mut media = Media::default();
    let mut tracks = Vec::new();
    let mut tags = Vec::new();
    let mut budget = 1024 * 1024u64;
    let mut end = len;
    let mut segment = None;
    let mut index = None;
    let mut tail = len;
    let mut first_cluster = None;
    let mut scale = Some(1_000_000u64);
    for i in 0..128 {
        let pos = file.stream_position().ok()?;
        if pos == end {
            break;
        }
        let (id, size) = header(&mut file.take(end.checked_sub(pos)?))?;
        let start = file.stream_position().ok()?;
        if i == 0 && id != EBML {
            return None;
        }
        if id == SEGMENT && segment.is_none() {
            segment = Some(start);
            if let Some(size) = size {
                end = start.checked_add(size).filter(|&e| e <= len)?;
            }
            continue;
        }
        if id == CLUSTER && segment.is_some() {
            // Only follow offsets beyond a known cluster boundary.
            if let Some(next) = size
                .and_then(|n| start.checked_add(n))
                .filter(|n| *n <= end)
            {
                first_cluster = Some(pos);
                tail = next;
            } else {
                tail = end;
            }
            break;
        }
        let size = size?;
        let next = start.checked_add(size).filter(|&e| e <= end)?;
        if id == SEEK_HEAD
            && index.is_none()
            && let Some(segment_start) = segment
        {
            index = Some(TagIndex {
                segment_start,
                start,
                size,
            });
        }
        if i == 0 || (segment.is_some() && matches!(id, INFO | TRACKS | TAGS) && size <= budget) {
            budget = budget.checked_sub(size)?;
            let mut body = vec![0; size as usize];
            file.read_exact(&mut body).ok()?;
            match id {
                EBML => {
                    media.container = match unpad(get(&body, 0x4282)?) {
                        b"matroska" => "Matroska",
                        b"webm" => "WebM",
                        _ => return None,
                    }
                    .to_owned()
                }
                INFO => {
                    if get(&body, 0x2ad7b1).is_some() {
                        scale = uint(&body, 0x2ad7b1).filter(|&n| n > 0);
                    }
                    media.duration_ms = scale.and_then(|_| duration_ms(&body)).unwrap_or(0);
                }
                TRACKS => tracks = body,
                TAGS => tags.push(body),
                _ => (),
            }
        } else {
            file.seek(SeekFrom::Start(next)).ok()?;
        }
    }
    let track = extract(&tracks, &mut media)?;
    let mut stats = stats::Stats::default();
    // A UID selects tag targets. A block uses the independent TrackNumber.
    // Do not assign data to a track when another entry claims the same ID.
    let unique = |key| {
        let id = uint(track, key).filter(|&id| id != 0)?;
        let count = children(&tracks)
            .filter(|(kind, entry)| *kind == 0xae && uint(entry, key) == Some(id))
            .take(2)
            .count();
        (count == 1).then_some(id)
    };
    if let Some(uid) = unique(0x73c5) {
        for tag in &tags {
            stats.merge(stats::read(tag, uid));
        }
        let need_time =
            media.duration_ms == 0 && stats.duration.is_none() && unique(0xd7).is_some();
        if (stats.explicit.is_none() || need_time)
            && let Some(index) = index
            && let Some(later) = index.statistics(file, tail..end, budget, uid)
        {
            stats.merge(later);
        }
        media.video_bps = stats.bitrate().unwrap_or(0);
        if media.duration_ms == 0 && media.video_bps != 0 {
            media.duration_ms = stats.duration.map(blocks::millis).unwrap_or(0);
        }
    }
    if let Some(start) = first_cluster
        && unique(0xd7).is_some()
    {
        blocks::inspect(file, start..end, track, scale, &mut media);
    }
    if media.duration_ms == 0 {
        media.duration_ms = stats.duration.map(blocks::millis).unwrap_or(0);
    }
    Some(media)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn element(id: u32, body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 0x3fff);
        let mut out = id.to_be_bytes()[(id.leading_zeros() / 8) as usize..].to_vec();
        out.extend_from_slice(&(0x4000 | body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn sample(doctype: &[u8], video: &[u8]) -> Vec<u8> {
        let mut buffer = element(EBML, &element(0x4282, doctype));
        buffer.extend_from_slice(&SEGMENT.to_be_bytes());
        buffer.push(0xff); // unknown Segment size
        buffer.extend(element(
            INFO,
            &[
                element(0x4489, &2.5_f64.to_be_bytes()),
                element(0x2ad7b1, &2_000_000_u32.to_be_bytes()),
            ]
            .concat(),
        ));
        let track = element(
            0xae,
            &[
                element(0x83, &[1]),
                element(0x86, b"V_VP9"),
                element(0xe0, video),
            ]
            .concat(),
        );
        let audio = element(
            0xae,
            &[
                element(0x83, &[2]),
                element(0x86, b"A_OPUS"),
                element(0xe1, &element(0x9f, &[6])),
            ]
            .concat(),
        );
        buffer.extend(element(TRACKS, &[audio.clone(), track, audio].concat()));
        buffer
    }

    fn read(data: &[u8]) -> Option<Media> {
        probe(&mut Cursor::new(data), data.len() as u64)
    }

    #[test]
    fn raw_ebml_track_fields_and_time_scale_are_respected() {
        let video = [
            element(0xb0, &1920u16.to_be_bytes()),
            element(0xba, &1080u16.to_be_bytes()),
            element(
                0x55b0,
                &[element(0x55b2, &[10]), element(0x55ba, &[18])].concat(),
            ),
        ]
        .concat();
        let mut buffer = sample(b"webm", &video);
        buffer.extend(CLUSTER.to_be_bytes());
        buffer.push(0xff);
        let boundary = buffer.len() as u64;
        buffer.extend(sample(b"matroska", &[]));
        let mut c = Cursor::new(&buffer);
        let media = probe(&mut c, buffer.len() as u64).unwrap();
        assert_eq!(c.position(), boundary);
        assert_eq!(&media.container, "WebM");
        assert_eq!((media.width, media.height, media.depth), (1920, 1080, 10));
        assert_eq!(&media.video, "VP9");
        assert_eq!(&media.range, "HLG");
        assert_eq!(
            media.audio,
            [super::super::AudioTrack {
                codec: "Opus",
                channels: 6
            }]
        );
        assert_eq!(media.duration_ms, 5);
    }

    #[test]
    fn matroska_no_measurements_invented_for_missing_fields_or_bad_lengths() {
        let data = sample(b"matroska", &[0xb0, 0x83, 1, 2]);
        for n in 0..data.len() {
            assert!(read(&data[..n]).is_none());
        }
        let media = read(&data).unwrap();
        assert_eq!(&media.container, "Matroska");
        assert_eq!((media.width, media.depth, media.video_bps), (0, 0, 0));
        assert!(media.range.is_empty());
        assert!(read(&sample(b"other", &[])).is_none());
        for mut bytes in [
            vec![0],
            vec![0xff, 0],
            vec![0x88, 0x81],
            vec![0x08, 0xff, 0xff, 0xff, 0xff, 0xff],
        ] {
            assert!(children(&bytes).next().is_none());
            bytes.fill(0);
            assert!(read(&bytes).is_none());
        }
    }

    #[test]
    fn bitrate_tags_must_be_scoped_to_the_selected_video_track() {
        let tag = |uid, value: &[u8]| {
            element(
                0x7373,
                &[
                    element(0x63c0, &element(0x63c5, &[uid])),
                    element(
                        0x67c8,
                        &[element(0x45a3, b"BPS"), element(0x4487, value)].concat(),
                    ),
                ]
                .concat(),
            )
        };
        let tags = [tag(0, b"123"), tag(1, b"192000"), tag(2, b"3100000")].concat();
        assert_eq!(stats::read(&tags, 2).bitrate(), Some(3_100_000));
        assert_eq!(stats::read(&tags, 3).bitrate(), None);
        assert_eq!(precision("H.264", &[1, 100, 0, 0, 0, 1, 0xff, 0xff]), None);
        assert_eq!(precision("AV1", &[0x81, 0, 0x40, 0]), Some(10));
        let mut hvcc = [0u8; 23];
        hvcc[0] = 1;
        hvcc[17] = 0xfa;
        assert_eq!(precision("H.265", &hvcc), Some(10));
    }

    #[test]
    fn padded_doctypes_preserve_tracks_but_embedded_text_is_rejected() {
        let video = element(0xb0, &128u16.to_be_bytes());
        for (doctype, container) in [
            (b"matroska\0".as_slice(), "Matroska"),
            (b"webm\0\0".as_slice(), "WebM"),
        ] {
            let media = read(&sample(doctype, &video)).unwrap();
            assert_eq!(media.container, container);
            assert_eq!(
                (media.video.as_str(), media.width, media.duration_ms),
                ("VP9", 128, 5)
            );
            assert_eq!(media.audio[0].codec, "Opus");
        }
        assert!(read(&sample(b"webm\0broken", &video)).is_none());
    }

    fn wrapped_track(id: &[u8], kind: u8, private: &[u8], settings: &[u8]) -> Vec<u8> {
        element(
            0xae,
            &[
                element(0x83, &[kind]),
                element(0x86, id),
                element(0x63a2, private),
                element(if kind == 1 { 0xe0 } else { 0xe1 }, settings),
            ]
            .concat(),
        )
    }

    #[test]
    fn wrapped_video_uses_fourcc_without_guessing_component_depth() {
        let mut header = [0; 44];
        header[..4].copy_from_slice(&44u32.to_le_bytes());
        header[12] = 1;
        header[14] = 24;
        for (code, expected) in [
            (b"FFV1", "FFV1"),
            (b"HFYU", "HuffYUV"),
            (b"FFVH", "FFVHuff"),
            (b"WMV1", "WMV 7"),
            (b"WMV2", "WMV 8"),
            (b"WMV3", "WMV 9"),
            (b"wvc1", "VC-1"),
            (b"XVID", "MPEG-4 Part 2"),
            (b"H264", "H.264"),
            (b"????", ""),
        ] {
            header[16..20].copy_from_slice(code);
            let mut media = Media::default();
            let track = wrapped_track(b"V_MS/VFW/FOURCC\0", 1, &header, &element(0xb0, &[160]));
            extract(&track, &mut media).unwrap();
            assert_eq!(media.video, expected);
            assert_eq!((media.width, media.depth), (160, 0));
            assert!(media.range.is_empty());
        }
    }

    #[test]
    fn private_headers_must_fit_their_own_track() {
        let mut header = [0; 40];
        header[0] = 40;
        header[12] = 1;
        header[16..20].copy_from_slice(b"FFV1");
        for n in 0..40 {
            assert_eq!(vfw_codec(&header[..n]), None);
        }
        for size in [0, 39, 41, 255] {
            header[0] = size;
            assert_eq!(vfw_codec(&header), None);
        }
        header[0] = 40;
        header[12] = 0;
        assert_eq!(vfw_codec(&header), None);
        let mut wave = [0; 40];
        wave[..4].copy_from_slice(&[0xfe, 0xff, 2, 0]);
        wave[16] = 22;
        wave[24..40].copy_from_slice(&[1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
        for n in 0..40 {
            assert!(acm_format(&wave[..n]).is_none_or(|(name, _)| name.is_empty()));
        }
        assert_eq!(acm_format(&wave), Some(("PCM", 2)));
        wave[39] = 0;
        assert_eq!(acm_format(&wave), Some(("", 2)));
    }

    #[test]
    fn wrapped_audio_preserves_channel_pairs_and_prefers_explicit_counts() {
        let mut wave = [0; 18];
        wave[..4].copy_from_slice(&[0x61, 1, 2, 0]);
        let mut tracks = wrapped_track(b"V_VP9", 1, &[], &[]);
        tracks.extend(wrapped_track(b"A_MS/ACM", 2, &wave, &[]));
        tracks.extend(wrapped_track(b"A_WAVPACK4", 2, &[], &element(0x9f, &[6])));
        tracks.extend(wrapped_track(b"A_MS/ACM", 2, &wave, &element(0x9f, &[6])));
        tracks.extend(wrapped_track(
            b"A_MS/ACM",
            2,
            &wave[..9],
            &element(0x9f, &[1]),
        ));
        wave[..4].copy_from_slice(&[2, 0, 129, 0]);
        tracks.extend(wrapped_track(b"A_MS/ACM", 2, &wave, &[]));
        let mut media = Media::default();
        extract(&tracks, &mut media).unwrap();
        let pairs: Vec<_> = media.audio.iter().map(|t| (t.codec, t.channels)).collect();
        assert_eq!(
            pairs,
            [
                ("WMA", 2),
                ("WavPack", 6),
                ("WMA", 6),
                ("", 1),
                ("ADPCM", 0)
            ]
        );
    }

    fn rate_tag(uid: u8, name: &[u8], value: &[u8]) -> Vec<u8> {
        element(
            0x7373,
            &[
                element(0x63c0, &element(0x63c5, &[uid])),
                element(
                    0x67c8,
                    &[element(0x45a3, name), element(0x4487, value)].concat(),
                ),
            ]
            .concat(),
        )
    }

    #[test]
    fn missing_or_invalid_bitrate_does_not_hide_a_later_track_value() {
        let mut tags = element(
            0x7373,
            &[
                element(0x63c0, &element(0x63c5, &[7])),
                element(0x67c8, &element(0x45a3, b"BPS")),
            ]
            .concat(),
        );
        for value in [
            b"0".as_slice(),
            b"",
            b"nan",
            b"+15000",
            b"100kbps",
            b"18446744073709551616",
            b"0000000000000000000000001",
            b"123\0bad",
            &[255],
        ] {
            tags.extend(rate_tag(7, b"BPS", value));
        }
        tags.extend(rate_tag(7, b"BPS-other", b"12345"));
        tags.extend(rate_tag(0, b"BPS", b"54321"));
        tags.extend(rate_tag(2, b"BPS", b"192000"));
        assert_eq!(stats::read(&tags, 7).bitrate(), None);
        tags.extend(rate_tag(7, b"BPS-ENG\0", b" 4567890 \0"));
        assert_eq!(stats::read(&tags, 7).bitrate(), Some(4_567_890));
    }

    fn indexed_sample(
        prefix: &[u8],
        tail: &[u8],
        offset: Option<u64>,
        known_size: bool,
    ) -> Vec<u8> {
        let head = |position: u64| {
            element(
                SEEK_HEAD,
                &element(
                    0x4dbb,
                    &[
                        element(0x53ab, &TAGS.to_be_bytes()),
                        element(0x53ac, &position.to_be_bytes()),
                    ]
                    .concat(),
                ),
            )
        };
        let track = element(
            0xae,
            &[
                element(0x83, &[1]),
                element(0x73c5, &[7]),
                element(0x86, b"V_VP8"),
                element(0xe0, &element(0xb0, &[128])),
            ]
            .concat(),
        );
        let before = [
            element(TRACKS, &track),
            prefix.to_vec(),
            element(CLUSTER, &[0x55; 512]),
        ]
        .concat();
        let position = offset.unwrap_or((head(0).len() + before.len()) as u64);
        let data = [head(position), before, tail.to_vec()].concat();
        let mut file = element(EBML, &element(0x4282, b"webm\0"));
        if known_size {
            file.extend(element(SEGMENT, &data));
        } else {
            file.extend(SEGMENT.to_be_bytes());
            file.push(0xff);
            file.extend(data);
        }
        file
    }

    #[test]
    fn indexed_tags_use_segment_relative_offsets_and_the_selected_track() {
        let tail = element(
            TAGS,
            &[
                rate_tag(2, b"BPS", b"192000"),
                rate_tag(7, b"BITSPS\0", b"1234567\0"),
            ]
            .concat(),
        );
        for known in [true, false] {
            let bytes = indexed_sample(
                &element(TAGS, &rate_tag(7, b"BPS", b"0")),
                &tail,
                None,
                known,
            );
            let media = read(&bytes).unwrap();
            assert_eq!(media.video_bps, 1_234_567);
        }
        let prefix = [
            element(TAGS, &rate_tag(7, b"BPS", b"990000")),
            element(TAGS, &rate_tag(2, b"BPS", b"192000")),
        ]
        .concat();
        let bytes = indexed_sample(&prefix, &tail, None, true);
        let mut file = Cursor::new(&bytes);
        assert_eq!(
            probe(&mut file, bytes.len() as u64).unwrap().video_bps,
            990_000
        );
        // No index lookup or read of movie data when the header already gave the bitrate.
        assert_eq!(file.position() as usize, bytes.len() - tail.len() - 512);
    }

    #[test]
    fn damaged_indexes_leave_other_technical_details_available() {
        let body = rate_tag(7, b"BPS", b"1234567");
        let tail = element(TAGS, &body);
        let mut short = tail.clone();
        short.pop();
        let mut unknown = TAGS.to_be_bytes().to_vec();
        unknown.push(0xff);
        unknown.extend(&body);
        let mut outside = indexed_sample(&[], &[], None, true);
        outside.extend(&tail);
        for data in [
            indexed_sample(&[], &tail, Some(u64::MAX), true),
            indexed_sample(&[], &tail, Some(0), false),
            indexed_sample(&[], &element(SEEK_HEAD, &body), None, true),
            indexed_sample(&[], &short, None, true),
            indexed_sample(&[], &unknown, None, false),
            indexed_sample(
                &[],
                &element(TAGS, &rate_tag(2, b"BPS", b"192000")),
                None,
                true,
            ),
            outside,
        ] {
            let media = read(&data).unwrap();
            assert_eq!(
                (media.video.as_str(), media.width, media.video_bps),
                ("VP8", 128, 0)
            );
        }
    }

    #[test]
    fn header_and_indexed_tags_share_one_metadata_limit() {
        let tags = element(TAGS, &rate_tag(7, b"BPS", b"1234567"));
        let data = indexed_sample(&[], &tags, None, true);
        let start = data
            .windows(4)
            .position(|w| w == SEEK_HEAD.to_be_bytes())
            .unwrap();
        let head = &mut &data[start..];
        let (_, size) = header(head).unwrap();
        let index = TagIndex {
            segment_start: start as u64,
            start: (data.len() - head.len()) as u64,
            size: size.unwrap(),
        };
        let range = (data.len() - tags.len()) as u64..data.len() as u64;
        let limit = index.size + (tags.len() - 6) as u64;
        for (budget, result) in [(0, None), (limit - 1, None), (limit, Some(1_234_567))] {
            assert_eq!(
                index
                    .statistics(&mut Cursor::new(&data), range.clone(), budget, 7)
                    .and_then(|s| s.bitrate()),
                result
            );
        }
    }

    #[test]
    fn selected_track_uses_its_own_colour_or_video_configuration() {
        let track = |code: Option<u8>, mapping: &[u8], default: u8| {
            let colour = code
                .map(|x| element(0x55b0, &element(0x55ba, &[x])))
                .unwrap_or_default();
            element(
                0xae,
                &[
                    element(0x83, &[1]),
                    element(0x88, &[default]),
                    element(0x86, b"V_MPEG4/ISO/AVC"),
                    element(0x63a2, super::super::colour::samples::AVC),
                    element(0xe0, &colour),
                    mapping.to_vec(),
                ]
                .concat(),
            )
        };
        let mut media = Media::default();
        for (code, expected) in [
            (None, "SDR"),
            (Some(2), "SDR"),
            (Some(18), "HLG"),
            (Some(16), "PQ"),
        ] {
            extract(&track(code, &[], 1), &mut media).unwrap();
            assert_eq!(media.range, expected);
            assert_eq!(media.depth, 8);
        }
        let dv = element(
            0x41e4,
            &[
                element(0x41e7, b"dvvC"),
                element(0x41ed, &[1, 0, 16, 29, 16]),
            ]
            .concat(),
        );
        let data = [track(Some(16), &dv, 0), track(None, &[], 1)].concat();
        extract(&data, &mut media).unwrap();
        assert_eq!(media.range, "SDR");
    }

    #[test]
    fn dolby_vision_mapping_overrides_base_layer_only_with_configuration() {
        let read = |kind: &[u8], config: &[u8]| {
            let mapping = element(
                0x41e4,
                &[element(0x41e7, kind), element(0x41ed, config)].concat(),
            );
            let video = element(0xe0, &element(0x55b0, &element(0x55ba, &[16])));
            let track = element(
                0xae,
                &[
                    element(0x83, &[1]),
                    element(0x86, b"V_MPEGH/ISO/HEVC"),
                    video,
                    mapping,
                ]
                .concat(),
            );
            let mut media = Media::default();
            extract(&track, &mut media).unwrap();
            media.range
        };
        assert_eq!(read(b"dvcC", &[1, 0, 10, 29, 0]), "Dolby Vision");
        assert_eq!(read(b"dvvC", &[1, 0, 16, 29, 16]), "Dolby Vision");
        assert_eq!(read(b"dvvC", &[1, 0, 16]), "PQ");
        assert_eq!(read(b"dvvC", &[]), "PQ");
        assert_eq!(read(b"other", &[1, 0, 16, 29, 16]), "PQ");
    }

    #[test]
    fn microsoft_mpeg4_uses_native_and_windows_identifiers() {
        let mut vfw = [0; 40];
        vfw[0] = 40;
        vfw[12] = 1;
        vfw[16..20].copy_from_slice(b"MP42");
        for (id, expected) in [
            (b"V_MPEG4/MS/V3".as_slice(), "Microsoft MPEG-4 v3"),
            (b"V_MS/VFW/FOURCC", "Microsoft MPEG-4 v2"),
        ] {
            let track = wrapped_track(id, 1, &vfw, &[]);
            let mut media = Media::default();
            extract(&track, &mut media).unwrap();
            assert_eq!(media.video, expected);
        }
    }

    fn statistic(name: &[u8], value: &[u8], lang: &[u8]) -> Vec<u8> {
        element(
            0x67c8,
            &[
                element(0x45a3, name),
                element(0x4487, value),
                element(0x447a, lang),
            ]
            .concat(),
        )
    }

    fn scoped(uid: u8, fields: &[u8]) -> Vec<u8> {
        let mut body = element(0x63c0, &element(0x63c5, &[uid]));
        body.extend(fields);
        element(0x7373, &body)
    }

    #[test]
    fn statistics_require_one_track_target_tag_and_language() {
        let bytes = statistic(b"NUMBER_OF_BYTES", b"1200", b"eng");
        let time = statistic(b"DURATION", b"00:00:00.125000000", b"eng");
        let tag = scoped(7, &[bytes.clone(), time.clone()].concat());
        let s = stats::read(&tag, 7);
        assert_eq!((s.bitrate(), s.duration), (Some(76800), Some(125_000_000)));
        assert_eq!(stats::read(&tag, 6).bitrate(), None);
        let cross_tag = [scoped(7, &bytes), scoped(7, &time)].concat();
        assert_eq!(stats::read(&cross_tag, 7).bitrate(), None);
        for other in [
            statistic(b"DURATION-eng", b"00:00:00.125", b"eng"),
            statistic(b"DURATION", b"00:00:00.125", b"fra"),
            [time.clone(), statistic(b"DURATION", b"00:00:05", b"eng")].concat(),
        ] {
            let tag = scoped(7, &[bytes.clone(), other].concat());
            assert_eq!(stats::read(&tag, 7).bitrate(), None);
        }
    }

    #[test]
    fn a_later_explicit_rate_beats_paired_fractional_statistics() {
        let tag = scoped(
            7,
            &[
                statistic(b"number_of_bytes-ENG", b"125000", b"und"),
                statistic(b"Duration-eng", b"00:00:00.500500000", b"und"),
            ]
            .concat(),
        );
        let mut s = stats::read(&tag, 7);
        assert_eq!(s.bitrate(), Some(1_998_001));
        s.merge(stats::read(&rate_tag(7, b"BPS", b"2300000"), 7));
        assert_eq!(s.bitrate(), Some(2_300_000));
        assert_eq!(s.duration, Some(500_500_000));
    }

    #[test]
    fn invalid_clocks_and_overflowing_rates_are_not_statistics() {
        for invalid in [
            "00:00:00",
            "01:60:00",
            "00:00:60",
            "00:00:01.",
            "00:01:01..1",
            "00:00:01.1234567890",
            "00:00:-1",
            "01:02",
            "999999999999:00:00",
        ] {
            let tag = scoped(7, &statistic(b"DURATION", invalid.as_bytes(), b"eng"));
            assert_eq!(stats::read(&tag, 7).duration, None);
        }
        assert!(stats::rate(u64::MAX, 1).is_none());
        assert!(stats::rate(12, 0).is_none());
    }

    fn stream(default_ns: Option<u64>, extras: &[u8], body: &[u8]) -> Vec<u8> {
        let mut result = element(EBML, &element(0x4282, b"matroska"));
        let mut track = [
            element(0x83, &[1]),
            element(0xd7, &[3]),
            element(0x73c5, &[7]),
            element(0x86, b"V_VP8"),
            element(
                0xe0,
                &[element(0xb0, &[160]), element(0xba, &[96])].concat(),
            ),
        ]
        .concat();
        if let Some(ns) = default_ns {
            track.extend(element(0x23e383, &ns.to_be_bytes()));
        }
        let mut data = element(TRACKS, &element(0xae, &track));
        data.extend(extras);
        data.extend(body);
        result.extend(element(SEGMENT, &data));
        result
    }

    fn frame(track: u8, t: i16, flags: u8) -> Vec<u8> {
        let mut data = vec![0x80 | track];
        data.extend(t.to_be_bytes());
        data.push(flags);
        data.extend([0x50, 0x44, 0, 0x9d, 1, 0x2a, 160, 0, 96, 0]);
        data
    }

    fn cluster_at(time: u64, order: &[i16]) -> Vec<u8> {
        let mut body = element(0xe7, &time.to_be_bytes());
        for &t in order {
            body.extend(element(0xa3, &frame(3, t, 0x80)));
        }
        element(CLUSTER, &body)
    }

    fn measured(data: &[u8]) -> (u64, u64) {
        let m = read(data).unwrap();
        assert_eq!(m.video, "VP8");
        assert_eq!((m.width, m.height), (160, 96));
        (m.duration_ms, m.video_bps)
    }

    #[test]
    fn reordered_blocks_use_the_video_clock_and_exclude_laced_audio() {
        let mut first = element(0xe7, &[80]);
        first.extend(element(0xa3, &frame(7, 500, 0x04)));
        first.extend(element(0xa3, &frame(3, -80, 0x80)));
        first.extend(element(0xa3, &frame(3, 40, 0x80)));
        let data = [element(CLUSTER, &first), cluster_at(160, &[-120, 0, -80])].concat();
        let movie = stream(Some(40_000_000), &[], &data);
        assert_eq!(measured(&movie), (200, 2000));
        assert_eq!(read(&movie).unwrap().depth, 8);
    }

    #[test]
    fn fractional_cadence_is_used_only_when_all_frame_times_agree() {
        let measure =
            |order: &[i16]| measured(&stream(Some(33_333_333), &[], &cluster_at(50, order)));
        assert_eq!(measure(&[0, 100, 33, 67, 167, 133]), (200, 2400));
        assert_eq!(measure(&[0, 33, 67, 100, 133, 200]), (233, 2057));
        assert_eq!(measure(&[0, 33, 33, 100]), (0, 0));
    }

    #[test]
    fn explicit_block_durations_can_override_a_shorter_default() {
        let mut body = element(0xe7, &[0]);
        for (t, ms) in [(0, 40), (40, 40), (80, 80)] {
            body.extend(element(
                0xa0,
                &[element(0x9b, &[ms]), element(0xa1, &frame(3, t, 0))].concat(),
            ));
        }
        for default in [Some(40_000_000), None] {
            assert_eq!(
                measured(&stream(default, &[], &element(CLUSTER, &body))),
                (160, 1500)
            );
        }
    }

    #[test]
    fn segment_duration_is_independent_of_the_selected_stream_bitrate() {
        let info = element(
            INFO,
            &[
                element(0x4489, &500.0f64.to_be_bytes()),
                element(0x2ad7b1, &2_000_000u32.to_be_bytes()),
            ]
            .concat(),
        );
        let movie = stream(
            Some(40_000_000),
            &info,
            &cluster_at(80, &[0, 20, 40, 60, 80]),
        );
        assert_eq!(measured(&movie), (1000, 2000));
        let tags = element(TAGS, &rate_tag(7, b"BPS", b"430000"));
        let movie = stream(Some(40_000_000), &tags, &cluster_at(80, &[0, 20, 40]));
        assert_eq!(measured(&movie), (80, 430000));
    }

    #[test]
    fn damaged_or_restarted_clusters_cannot_publish_a_partial_rate() {
        let first = cluster_at(2000, &[0, 40, 80]);
        for suffix in [
            cluster_at(0, &[0, 40]),
            element(0xa3, &frame(3, 120, 0x80)),
            element(
                CLUSTER,
                &[element(0xe7, &[1]), element(0xa3, &frame(3, 120, 0x86))].concat(),
            ),
            element(CLUSTER, &[0xe7, 0x81, 0, 0xa3, 0x98, 0]),
            vec![0x1f, 0x43, 0xb6, 0x75, 0xff],
        ] {
            let area = [first.clone(), suffix].concat();
            assert_eq!(measured(&stream(Some(40_000_000), &[], &area)), (0, 0));
            let tag = element(TAGS, &rate_tag(7, b"BPS", b"504120"));
            assert_eq!(
                measured(&stream(Some(40_000_000), &tag, &area)),
                (0, 504120)
            );
        }
    }

    #[test]
    fn indexed_statistics_must_start_at_a_segment_element_boundary() {
        let tag = element(TAGS, &rate_tag(7, b"BPS", b"740000"));
        let false_target = element(CLUSTER, &element(0xa3, &tag));
        let token = |p: u64| {
            element(
                0x4dbb,
                &[
                    element(0x53ab, &TAGS.to_be_bytes()),
                    element(0x53ac, &p.to_be_bytes()),
                ]
                .concat(),
            )
        };
        let base = token(0).len() as u64;
        let index = TagIndex {
            segment_start: 0,
            start: 0,
            size: base,
        };
        let end = base + false_target.len() as u64;
        let mut cursor = Cursor::new([token(end - tag.len() as u64), false_target].concat());
        assert!(index.statistics(&mut cursor, base..end, 1024, 7).is_none());
    }
}
