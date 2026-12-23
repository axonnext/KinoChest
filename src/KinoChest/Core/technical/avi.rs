//! AVI stores stream formats before the movie data. Read the first RIFF
//! segment's header lists, even when playback spans additional AVIX segments.
use super::Media;
use std::io::{Read, Seek, SeekFrom};

fn uint(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("fixed header field"))
}

fn read<R: Read + Seek, const N: usize>(file: &mut R, pos: u64) -> Option<[u8; N]> {
    let mut buf = [0; N];
    file.seek(SeekFrom::Start(pos)).ok()?;
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

#[derive(Default)]
struct Timing {
    frames: u32,
    scale: u32,
    rate: u32,
    full_frames: u32,
    main_frames: u32,
    micros: u32,
}

impl Timing {
    fn duration_ms(&self) -> u64 {
        // OpenDML's dmlh counts the whole movie. An older avih can
        // describe only the first RIFF segment.
        let frames = [self.full_frames, self.frames, self.main_frames]
            .into_iter()
            .find(|&v| v != 0 && v != u32::MAX)
            .unwrap_or(0);
        if self.scale != 0 && self.rate != 0 {
            let ms = u128::from(frames) * u128::from(self.scale) * 1000 / u128::from(self.rate);
            u64::try_from(ms).unwrap_or(0)
        } else {
            u64::from(frames) * u64::from(self.micros) / 1000
        }
    }
}

// ASF and Matroska also use these Windows stream descriptions in CodecPrivate.
pub(super) fn fourcc(id: &[u8]) -> &'static str {
    let Ok(mut id) = <[u8; 4]>::try_from(id) else {
        return "";
    };
    id.make_ascii_uppercase();
    match &id {
        b"H264" | b"X264" | b"AVC1" | b"DAVC" => "H.264",
        b"H265" | b"X265" | b"HEVC" | b"HVC1" | b"HEV1" => "H.265",
        b"AV01" => "AV1",
        b"XVID" | b"DIVX" | b"DX50" | b"FMP4" | b"MP4V" | b"M4S2" => "MPEG-4 Part 2",
        b"MP42" => "Microsoft MPEG-4 v2",
        b"MP43" => "Microsoft MPEG-4 v3",
        b"MPG2" => "MPEG-2",
        b"MJPG" | b"JPEG" => "Motion JPEG",
        b"DVSD" | b"DVHD" | b"DVSL" => "DV",
        b"VP80" => "VP8",
        b"VP90" => "VP9",
        b"WMV1" => "WMV 7",
        b"WMV2" => "WMV 8",
        b"WMV3" => "WMV 9",
        b"WVC1" => "VC-1",
        b"FFV1" => "FFV1",
        b"FFVH" => "FFVHuff",
        b"HFYU" => "HuffYUV",
        b"\0\0\0\0" => "Uncompressed RGB",
        _ => "",
    }
}

pub(super) fn wave_format(bytes: &[u8]) -> Option<(&'static str, u32)> {
    bytes.get(..16)?;
    let channels = u16::from_le_bytes([bytes[2], bytes[3]]);
    let mut tag = u16::from_le_bytes([bytes[0], bytes[1]]);
    // WAVEFORMATEXTENSIBLE uses the subtype GUID for the WAVE format tag.
    if tag == 0xfffe
        && bytes.len() >= 40
        && u16::from_le_bytes([bytes[16], bytes[17]]) >= 22
        && bytes[26..40] == [0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
    {
        tag = u16::from_le_bytes([bytes[24], bytes[25]]);
    }
    let name = match tag {
        1 => "PCM",
        3 => "Float PCM",
        2 | 0x11 => "ADPCM",
        0x50 => "MPEG Audio",
        0x55 => "MP3",
        0xff | 0x1600 | 0x1601 => "AAC",
        0x160..=0x163 => "WMA",
        0x2000 => "AC-3",
        0x2001 => "DTS",
        0xf1ac => "FLAC",
        0x704f => "Opus",
        _ => "",
    };
    Some((name, channels.into()))
}

pub(super) fn probe<R: Read + Seek>(file: &mut R, len: u64) -> Option<Media> {
    if len < 12 {
        return None;
    }
    let riff: [u8; 12] = read(file, 0)?;
    let end = 8 + u64::from(uint(&riff, 4));
    if &riff[..4] != b"RIFF" || &riff[8..] != b"AVI " || end < 12 || end > len {
        return None;
    }
    let mut media = Media {
        container: "AVI".into(),
        ..Media::default()
    };
    let mut timing = Timing::default();
    let mut video_seen = false;
    // Only descend through RIFF > hdrl > strl/odml. Unrecognised lists
    // and padding (including large JUNK chunks) are skipped by offset.
    let mut stack = vec![(*b"AVI ", 12_u64, end)];
    let mut stream = [0; 4];
    for _ in 0..1024 {
        let (scope, pos, limit) = stack.last_mut()?;
        if pos == limit {
            if scope == b"hdrl" {
                media.duration_ms = timing.duration_ms();
                return video_seen.then_some(media);
            }
            stack.pop();
            continue;
        }
        if *limit - *pos < 8 {
            return None;
        }
        let hdr: [u8; 8] = read(file, *pos)?;
        let size = u64::from(uint(&hdr, 4));
        let data = *pos + 8;
        let next = data + size;
        *pos = next + (size & 1);
        if *pos > *limit {
            return None;
        }
        match (&*scope, &hdr[..4]) {
            (b"AVI " | b"hdrl", b"LIST") if size >= 4 => {
                let name: [u8; 4] = read(file, data)?;
                match (&*scope, &name) {
                    (b"AVI ", b"hdrl") | (b"hdrl", b"strl" | b"odml") => {
                        stack.push((name, data + 4, next));
                        stream = [0; 4];
                    }
                    (b"AVI ", b"movi") => return None,
                    _ => {}
                }
            }
            (b"hdrl", b"avih") if size >= 40 => {
                let h: [u8; 40] = read(file, data)?;
                timing.micros = uint(&h, 0);
                timing.main_frames = uint(&h, 16);
                media.width = uint(&h, 32);
                media.height = uint(&h, 36);
            }
            (b"odml", b"dmlh") if size >= 4 => {
                timing.full_frames = u32::from_le_bytes(read(file, data)?);
            }
            (b"strl", b"strh") if size >= 36 => {
                let h: [u8; 36] = read(file, data)?;
                stream.copy_from_slice(&h[..4]);
                if &stream == b"vids" {
                    if video_seen {
                        stream = [0; 4];
                        continue;
                    }
                    video_seen = true;
                    timing.scale = uint(&h, 20);
                    timing.rate = uint(&h, 24);
                    timing.frames = uint(&h, 32);
                    if uint(&h, 4) != 0 {
                        media.video = fourcc(&h[4..8]).into();
                    }
                }
            }
            (b"strl", b"strf") if &stream == b"vids" && size >= 40 => {
                let f: [u8; 40] = read(file, data)?;
                if !(40..=size).contains(&u64::from(uint(&f, 0))) {
                    return None;
                }
                let width = uint(&f, 4) as i32;
                let height = uint(&f, 8) as i32;
                if width > 0 && height != 0 && height != i32::MIN {
                    media.width = width as u32;
                    media.height = height.unsigned_abs();
                }
                // biBitCount describes the packed pixel, not per-channel depth.
                let compressed = fourcc(&f[16..20]);
                if !compressed.is_empty() {
                    media.video = compressed.into();
                }
                if matches!(media.video.as_str(), "H.264" | "H.265")
                    && size > 40
                    && size - 40 <= super::colour::MAX_CONFIG as u64
                {
                    let mut extra = vec![0; size as usize - 40];
                    file.read_exact(&mut extra).ok()?;
                    super::colour::read_annex_b_header(&extra, &mut media);
                }
            }
            (b"strl", b"strf") if &stream == b"auds" && size >= 16 => {
                let (codec, channels) = if size >= 40 {
                    wave_format(&read::<_, 40>(file, data)?)
                } else {
                    wave_format(&read::<_, 16>(file, data)?)
                }?;
                media.add_audio(codec, channels);
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(kind: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        let mut out = kind.to_vec();
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
        if !bytes.len().is_multiple_of(2) {
            out.push(0);
        }
        out
    }

    fn movie() -> Vec<u8> {
        let mut v = [0; 56];
        v[..4].copy_from_slice(b"vids");
        v[20..24].copy_from_slice(&1_u32.to_le_bytes());
        v[24..28].copy_from_slice(&25_u32.to_le_bytes());
        v[32..36].copy_from_slice(&100_u32.to_le_bytes());
        let mut f = [0; 40];
        f[..4].copy_from_slice(&40_u32.to_le_bytes());
        f[4..8].copy_from_slice(&1920_i32.to_le_bytes());
        f[8..12].copy_from_slice(&(-1080_i32).to_le_bytes());
        f[14] = 24;
        f[16..20].copy_from_slice(b"xvid");
        let mut a = [0; 56];
        a[..4].copy_from_slice(b"auds");
        let mut audio = [0; 16];
        audio[0] = 0x55;
        audio[2] = 2;
        let mut hdrl = b"hdrl".to_vec();
        hdrl.extend(chunk(b"JUNK", &[9; 5]));
        for (header, format) in [(&v, &f[..]), (&a, &audio[..])] {
            let mut track = b"strl".to_vec();
            track.extend(chunk(b"strh", header));
            track.extend(chunk(b"strf", format));
            hdrl.extend(chunk(b"LIST", &track));
        }
        let mut odml = b"odml".to_vec();
        odml.extend(chunk(b"dmlh", &250_u32.to_le_bytes()));
        hdrl.extend(chunk(b"LIST", &odml));
        let mut avi = b"AVI ".to_vec();
        avi.extend(chunk(b"LIST", &hdrl));
        chunk(b"RIFF", &avi)
    }

    fn parse(buf: &[u8]) -> Option<Media> {
        probe(&mut Cursor::new(buf), buf.len() as u64)
    }

    #[test]
    fn avi_uses_opendml_frame_count_and_separate_stream_formats() {
        let m = parse(&movie()).unwrap();
        assert_eq!(m.container, "AVI");
        assert_eq!((m.width, m.height, m.duration_ms), (1920, 1080, 10_000));
        assert_eq!(m.video, "MPEG-4 Part 2");
        assert_eq!(m.depth, 0);
        assert_eq!(
            m.audio,
            [super::super::AudioTrack {
                codec: "MP3",
                channels: 2
            }]
        );
    }

    #[test]
    fn avi_rejects_truncated_oversized_or_excessive_chunks() {
        let mut buf = movie();
        for n in 0..buf.len() {
            assert!(parse(&buf[..n]).is_none());
        }
        buf[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&buf).is_none());
        let mut oversized = b"AVI ".to_vec();
        oversized.extend(chunk(b"JUNK", &[]).repeat(1024));
        oversized.extend_from_slice(&movie()[12..]);
        assert!(parse(&chunk(b"RIFF", &oversized)).is_none());
    }

    #[test]
    fn avi_keeps_microsoft_mpeg4_versions_distinct_from_part_two() {
        for (code, expected) in [
            (b"MP42", "Microsoft MPEG-4 v2"),
            (b"mp43", "Microsoft MPEG-4 v3"),
            (b"MP4V", "MPEG-4 Part 2"),
        ] {
            let mut data = movie();
            let at = data.windows(4).position(|v| v == b"xvid").unwrap();
            data[at..at + 4].copy_from_slice(code);
            assert_eq!(parse(&data).unwrap().video, expected);
        }
    }
}
