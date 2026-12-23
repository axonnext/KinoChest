//! MPEG transport streams. Follow the programme tables, since the first
//! payload in file order can be audio or even belong to a different service.
use super::{Media, colour};
use std::io::{Read, Seek, SeekFrom};

const SAMPLE: usize = 1024 * 1024;
const TS_SIZE: usize = 188;
const PES_HEADER_MAX: usize = 9 + 255;

#[derive(Clone, Copy)]
struct Window<'a> {
    bytes: &'a [u8],
    stride: usize,
}

struct Packet<'a> {
    start: bool,
    reset: bool,
    counter: u8,
    data: &'a [u8],
}

fn word(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

impl<'a> Window<'a> {
    fn packets(self, pid: u16) -> impl Iterator<Item = Packet<'a>> {
        let offset = if self.stride == 192 { 4 } else { 0 };
        self.bytes
            .chunks_exact(self.stride)
            .filter_map(move |chunk| {
                let p = &chunk[offset..offset + TS_SIZE];
                // Ignore transport errors and scrambled data.
                if p[0] != 0x47
                    || p[1] & 0x80 != 0
                    || word(&p[1..]) & 0x1fff != pid
                    || p[3] & 0xc0 != 0
                {
                    return None;
                }
                let adaptation = p[3] & 0x20 != 0;
                let pos = if adaptation { 5 + usize::from(p[4]) } else { 4 };
                let reset = adaptation && p[4] != 0 && p[5] & 0x80 != 0;
                // Adaptation-only packets do not advance the payload counter,
                // but can signal a discontinuity even at the end of a sample.
                let payload = p[3] & 0x10 != 0;
                if payload && pos >= TS_SIZE || !payload && !(reset && pos == TS_SIZE) {
                    return None;
                }
                Some(Packet {
                    start: payload && p[1] & 0x40 != 0,
                    reset,
                    counter: p[3] & 15,
                    data: &p[pos..],
                })
            })
    }

    // A section may span packets. Never join across a continuity gap or
    // consume stuffing beyond the declared section and its MPEG-2 CRC.
    fn section(self, pid: u16, table: u8, programme: Option<u16>) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut next = None;
        for p in self.packets(pid) {
            let mut data = p.data;
            if p.reset || next != Some(p.counter) {
                bytes.clear();
            }
            next = Some((p.counter + 1) & 15);
            if p.start {
                let skip = usize::from(data[0]);
                let Some(rest) = data.get(1 + skip..) else {
                    bytes.clear();
                    continue;
                };
                if !bytes.is_empty() {
                    bytes.extend_from_slice(&data[1..1 + skip]);
                    if let Some(n) = valid_section(&bytes, programme) {
                        bytes.truncate(n);
                        return Some(bytes);
                    }
                    bytes.clear();
                }
                data = rest;
                if data.first() != Some(&table) {
                    continue;
                }
            } else if bytes.is_empty() {
                continue;
            }
            bytes.extend_from_slice(data);
            if let Some(n) = valid_section(&bytes, programme) {
                bytes.truncate(n);
                return Some(bytes);
            }
            if bytes.len() >= 3
                && (bytes.len() >= 3 + usize::from(word(&bytes[1..]) & 0xfff)
                    || bytes.len() >= 1024)
            {
                bytes.clear();
            }
        }
        None
    }
}

fn crc(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c11db7 } else { 0 };
        }
    }
    crc
}

fn valid_section(data: &[u8], programme: Option<u16>) -> Option<usize> {
    if data.len() < 12
        || data[1] & 0xf0 != 0xb0
        || data[5] & 1 == 0
        || programme.is_some_and(|n| word(&data[3..]) != n)
    {
        return None;
    }
    let len = 3 + usize::from(word(&data[1..]) & 0xfff);
    if !(12..=1024).contains(&len) || crc(data.get(..len)?) != 0 {
        return None;
    }
    Some(len - 4)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stream {
    pid: u16,
    codec: &'static str,
}

struct Programme {
    number: u16,
    video: Stream,
    audio: Vec<Stream>,
}

fn private_audio(mut descriptors: &[u8]) -> Option<&'static str> {
    while descriptors.len() >= 2 {
        let len = usize::from(descriptors[1]);
        let body = descriptors.get(2..2 + len)?;
        match (descriptors[0], body.get(..4)) {
            (0x6a, _) | (5, Some(b"AC-3")) => return Some("AC-3"),
            (0x7a, _) | (5, Some(b"EAC3")) => return Some("E-AC-3"),
            (0x7b, _) | (5, Some(b"DTS1" | b"DTS2" | b"DTS3")) => return Some("DTS"),
            _ => descriptors = &descriptors[2 + len..],
        }
    }
    None
}

fn streams(map: &[u8], bluray: bool) -> Option<Programme> {
    let info = usize::from(word(map.get(10..12)?) & 0xfff);
    let mut entries = map.get(12 + info..)?;
    let mut video = None;
    let mut audio = Vec::new();
    while !entries.is_empty() {
        let header = entries.get(..5)?;
        let pid = word(&header[1..]) & 0x1fff;
        let length = usize::from(word(&header[3..]) & 0xfff);
        let descriptors = entries.get(5..5 + length)?;
        entries = &entries[5 + length..];
        if !(0x10..0x1fff).contains(&pid) {
            continue;
        }
        let codec = match header[0] {
            0x01 => "MPEG-1",
            0x02 => "MPEG-2",
            0x10 => "MPEG-4 Part 2",
            0x1b => "H.264",
            0x24 => "H.265",
            kind => {
                let codec = match kind {
                    3 | 4 => "MPEG Audio",
                    0x0f => "AAC",
                    0x11 => "AAC LATM",
                    0x81 => "AC-3",
                    0x82 if bluray => "DTS",
                    0x83 if bluray => "TrueHD",
                    0x84 if bluray => "E-AC-3",
                    0x87 => "E-AC-3",
                    6 => private_audio(descriptors).unwrap_or_default(),
                    _ => "",
                };
                if !codec.is_empty() && audio.len() < 32 {
                    audio.push(Stream { pid, codec });
                }
                continue;
            }
        };
        video.get_or_insert(Stream { pid, codec });
    }
    Some(Programme {
        number: word(&map[3..]),
        video: video?,
        audio,
    })
}

fn programme(head: Window<'_>) -> Option<Programme> {
    let pat = head.section(0, 0, None)?;
    pat[8..]
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| word(p.as_slice()) != 0)
        .take(32)
        .find_map(|p| {
            let map = head.section(word(&p[2..]) & 0x1fff, 2, Some(word(p)))?;
            streams(&map, head.stride == 192)
        })
}

// Return only elementary bytes within the declared PES packet. Video can
// specify zero length, in which case the next start marks its end.
fn elementary(p: &[u8]) -> Option<&[u8]> {
    if p.len() < 9 || !p.starts_with(&[0, 0, 1]) || p[6] & 0xc0 != 0x80 {
        return None;
    }
    let len = usize::from(word(&p[4..]));
    let end = if len == 0 {
        p.len()
    } else {
        p.len().min(len + 6)
    };
    p.get(9 + usize::from(p[8])..end)
}

// Collect only the required prefix, starting at a PES boundary. A clock
// header can span transport packets just like an audio or video header.
#[derive(Default)]
struct PesPrefix {
    bytes: Vec<u8>,
    next: u8,
}

impl PesPrefix {
    fn append(&mut self, p: Packet<'_>, limit: usize) {
        if p.start {
            self.bytes.clear();
        } else if p.reset || self.next != p.counter || self.bytes.is_empty() {
            self.bytes.clear();
            return;
        }
        self.next = (p.counter + 1) & 15;
        let n = p.data.len().min(limit - self.bytes.len());
        self.bytes.extend_from_slice(&p.data[..n]);
    }
}

// A recording can start between keyframes. Try successive PES prefixes.
fn inspect(head: Window<'_>, pid: u16, limit: usize, mut consume: impl FnMut(&[u8]) -> bool) {
    let mut pes = PesPrefix::default();
    for p in head.packets(pid) {
        if p.start && elementary(&pes.bytes).is_some_and(&mut consume) {
            return;
        }
        pes.append(p, limit);
        if pes.bytes.len() == limit {
            if elementary(&pes.bytes).is_some_and(&mut consume) {
                return;
            }
            pes.bytes.clear();
        }
    }
    if let Some(data) = elementary(&pes.bytes) {
        consume(data);
    }
}

fn video_header(mut bytes: &[u8], out: &mut Media) -> bool {
    let prefix = |p: &[u8]| p.windows(3).position(|w| w == [0, 0, 1]);
    let Some(first) = prefix(bytes) else {
        return false;
    };
    bytes = &bytes[first + 3..];
    while !bytes.is_empty() {
        let end = prefix(bytes).unwrap_or(bytes.len());
        let unit = &bytes[..end];
        match out.video.as_str() {
            "MPEG-1" | "MPEG-2" if unit.len() >= 8 && unit[0] == 0xb3 => {
                let w = word(&unit[1..]) >> 4;
                let h = word(&unit[2..]) & 0xfff;
                if w != 0 && h != 0 && (1..=8).contains(&(unit[4] & 15)) {
                    out.width = w.into();
                    out.height = h.into();
                    out.depth = 8;
                }
            }
            "MPEG-2"
                if out.width != 0
                    && unit.len() >= 5
                    && unit[0] == 0xb5
                    && unit[1] & 0xf1 == 0x21 =>
            {
                out.range = colour::transfer(unit[3].into()).into();
            }
            "H.264" | "H.265" => {
                if let Some((width, height, depth, range)) = colour::sequence_info(&out.video, unit)
                {
                    out.width = width;
                    out.height = height;
                    out.depth = depth;
                    out.range = range.unwrap_or_default().into();
                    return true;
                }
            }
            _ => {}
        }
        if end == bytes.len() {
            break;
        }
        bytes = &bytes[end + 3..];
    }
    out.width != 0
}

fn pts(p: &[u8]) -> Option<i64> {
    elementary(p)?;
    if p[7] & 0x80 == 0 || p[8] < 5 {
        return None;
    }
    super::mpeg::timestamp(&p[9..], p[7] >> 6)
}

// Presentation order can differ from file order. Unwrap the 33-bit clock
// about the first timestamp, then include the last frame only when a stable
// frame interval can be measured. Never count the duration of other PIDs.
fn duration(head: Window<'_>, tail: Option<Window<'_>>, pid: u16) -> Option<u64> {
    let mut times = Vec::new();
    for sample in [Some(head), tail].into_iter().flatten() {
        let before = times.len();
        let mut pes = PesPrefix::default();
        for p in sample.packets(pid) {
            if p.reset && !times.is_empty() {
                return None;
            }
            pes.append(p, PES_HEADER_MAX);
            if pes.bytes.len() >= 9 && pes.bytes.len() >= 9 + usize::from(pes.bytes[8]) {
                if let Some(t) = pts(&pes.bytes) {
                    times.push(t);
                }
                pes.bytes.clear();
            }
        }
        if times.len() - before < 3 {
            return None;
        }
    }
    super::mpeg::clock_duration(times, tail.is_some())
}

pub(super) fn probe<R: Read + Seek>(input: &mut R, len: u64) -> Option<Media> {
    if len < 4 * TS_SIZE as u64 {
        return None;
    }
    input.rewind().ok()?;
    let mut bytes = vec![0; len.min(16 * 1024) as usize];
    input.read_exact(&mut bytes).ok()?;
    let (begin, stride) = crate::Core::signature::transport_layout(&bytes)?;
    let packets = (len - begin as u64) / stride as u64;
    let count = packets.min((SAMPLE / stride) as u64);
    let size = (count * stride as u64) as usize;
    let read = bytes.len();
    if begin + size > read {
        bytes.resize(begin + size, 0);
        input.read_exact(&mut bytes[read..]).ok()?;
    }
    let head = Window {
        bytes: &bytes[begin..begin + size],
        stride,
    };
    let mut out = Media {
        container: if stride == 192 { "M2TS" } else { "MPEG-TS" }.into(),
        ..Media::default()
    };
    let Some(Programme {
        number,
        video,
        audio,
    }) = programme(head)
    else {
        return Some(out);
    };
    out.video = video.codec.into();
    inspect(head, video.pid, colour::MAX_CONFIG, |data| {
        video_header(data, &mut out)
    });
    for track in audio {
        let mut codec = track.codec;
        let mut channels = 0;
        inspect(head, track.pid, PES_HEADER_MAX + 12, |p| {
            channels = audio_channels(codec, p);
            if channels != 0 && codec == "MPEG Audio" {
                codec = match (p[1] >> 1) & 3 {
                    1 => "MP3",
                    2 => "MP2",
                    _ => "MP1",
                };
            }
            channels != 0
        });
        out.add_audio(codec, channels);
    }
    let mut last = Vec::new();
    let tail = if packets > count {
        let start = begin as u64 + (packets - count) * stride as u64;
        last.resize(size, 0);
        if input.seek(SeekFrom::Start(start)).is_err() || input.read_exact(&mut last).is_err() {
            return Some(out);
        }
        Some(Window {
            bytes: &last,
            stride,
        })
    } else {
        None
    };
    // A joined recording may reuse the same PID for a different service.
    if let Some(end) = tail.and_then(programme)
        && (end.number != number || end.video != video)
    {
        return Some(out);
    }
    out.duration_ms = duration(head, tail, video.pid).unwrap_or_default();
    Some(out)
}
// The first audio frame must start at the PES payload boundary. Only the
// header needs to fit here. A frame can continue in later packets.
pub(super) fn audio_channels(codec: &str, payload: &[u8]) -> u32 {
    const DOLBY: [u32; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
    let p = payload;
    match codec {
        "AAC" if p.len() >= 7 && p[0] == 0xff && p[1] & 0xf6 == 0xf0 => {
            let header = if p[1] & 1 == 0 { 9 } else { 7 };
            let size =
                (usize::from(p[3] & 3) << 11) | (usize::from(p[4]) << 3) | usize::from(p[5] >> 5);
            if p.len() < header || size <= header || (p[2] >> 2) & 15 > 12 {
                return 0;
            }
            // ADTS layout zero needs a separate program configuration.
            match ((p[2] & 1) << 2) | (p[3] >> 6) {
                7 => 8,
                n => n.into(),
            }
        }
        "AC-3" if p.len() >= 7 && p.starts_with(&[0x0b, 0x77]) => {
            if p[4] >> 6 == 3 || p[4] & 63 > 37 || p[5] >> 3 > 10 {
                return 0;
            }
            let mode = p[6] >> 5;
            // Optional mix and surround flags precede the LFE bit.
            let shift = match mode {
                5 | 7 => 0,
                0 | 1 => 4,
                _ => 2,
            };
            DOLBY[mode as usize] + u32::from((p[6] >> shift) & 1)
        }
        "E-AC-3" if p.len() >= 6 && p.starts_with(&[0x0b, 0x77]) => {
            // Reject dependent substreams and reserved sample-rate codes.
            if !matches!(p[2] & 0xf8, 0 | 0x80)
                || u16::from_be_bytes([p[2] & 7, p[3]]) < 3
                || p[4] >> 4 == 15
                || !(11..=16).contains(&(p[5] >> 3))
            {
                return 0;
            }
            DOLBY[((p[4] >> 1) & 7) as usize] + u32::from(p[4] & 1)
        }
        "MPEG Audio" | "MP3" if p.len() >= 4 && p[0] == 0xff && p[1] & 0xe0 == 0xe0 => {
            let layer = (p[1] >> 1) & 3;
            if layer == 0
                || (codec == "MP3" && layer != 1)
                || (p[1] >> 3) & 3 == 1
                || p[2] >> 4 == 15
                || p[2] & 12 == 12
                || p[3] & 3 == 2
            {
                return 0;
            }
            if p[3] >> 6 == 3 { 1 } else { 2 }
        }
        "DTS" if p.len() >= 12 && p.starts_with(&[0x7f, 0xfe, 0x80, 1]) => {
            // Big-endian DTS core. Other packing modes require unpacking.
            let mode = ((p[7] & 15) << 2) | (p[8] >> 6);
            let lfe = (p[10] >> 1) & 3;
            if mode > 9 || lfe == 3 || !matches!((p[8] >> 2) & 15, 1..=3 | 6..=8 | 11..=15) {
                return 0;
            }
            [1, 2, 2, 2, 2, 3, 3, 4, 4, 5][mode as usize] + u32::from(lfe != 0)
        }
        _ => 0,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transport_audio_counts_come_from_complete_matching_frame_headers() {
        let cases: &[(&str, &[u8], u32)] = &[
            ("AAC", &[0xff, 0xf1, 0x4d, 0x80, 5, 0x7f, 0xfc], 6),
            ("AAC", &[0xff, 0xf1, 0x4d, 0xc0, 6, 0x1f, 0xfc], 8),
            ("MPEG Audio", &[0xff, 0xfd, 0xe4, 0xc4], 1),
            ("MP3", &[0xff, 0xfb, 0x94, 0x64], 2),
            ("AC-3", &[0x0b, 0x77, 0x28, 0x19, 0x1e, 0x40, 0xeb], 6),
            ("AC-3", &[0x0b, 0x77, 0x4f, 0x17, 0x14, 0x40, 0x47], 3),
            ("E-AC-3", &[0x0b, 0x77, 3, 0x7f, 0x3f, 0x87], 6),
            (
                "DTS",
                &[
                    0x7f, 0xfe, 0x80, 1, 0xfc, 0x3c, 0x75, 0xb2, 0x76, 0xc0, 5, 0x38,
                ],
                6,
            ),
        ];
        for &(codec, bytes, expected) in cases {
            assert_eq!(audio_channels(codec, bytes), expected);
            for n in 0..bytes.len() {
                assert_eq!(audio_channels(codec, &bytes[..n]), 0);
            }
            let mut shifted = vec![0];
            shifted.extend(bytes);
            assert_eq!(audio_channels(codec, &shifted), 0);
        }
    }

    #[test]
    fn transport_audio_ignores_unknown_layouts_and_invalid_or_unrelated_headers() {
        let cases: &[(&str, &[u8])] = &[
            ("AAC", &[0xff, 0xf1, 0x4c, 0, 6, 0xdf, 0xfc]),
            ("AAC", &[0xff, 0xf0, 0x4d, 0x80, 5, 0x7f, 0xfc]),
            ("AAC", &[0xff, 0xf1, 0x4d, 0x80, 0, 0, 0]),
            ("AC-3", &[0x0b, 0x77, 3, 0x7f, 0x3f, 0x87, 0xc0]),
            ("E-AC-3", &[0x0b, 0x77, 0x43, 0x7f, 0x3f, 0x87]),
            ("MP3", &[0xff, 0xfd, 0xe4, 0xc4]),
            ("MPEG Audio", &[0xff, 0xfb, 0xfc, 0x64]),
            (
                "DTS",
                &[
                    0x7f, 0xfe, 0x80, 1, 0xfc, 0x3c, 0x75, 0xb2, 0x76, 0xc0, 7, 0x38,
                ],
            ),
        ];
        for &(codec, bytes) in cases {
            assert_eq!(audio_channels(codec, bytes), 0);
        }
    }

    fn packet(pid: u16, start: bool, counter: u8, data: &[u8]) -> [u8; 188] {
        let mut p = [0xff; 188];
        p[0] = 0x47;
        p[1..3].copy_from_slice(&pid.to_be_bytes());
        if start {
            p[1] |= 0x40;
        }
        p[3] = 0x30 | (counter & 15);
        p[4] = (183 - data.len()) as u8;
        p[5] = 0;
        p[188 - data.len()..].copy_from_slice(data);
        p
    }
    fn window(bytes: &[u8]) -> Window<'_> {
        Window { bytes, stride: 188 }
    }

    fn table(id: u8, number: u16, contents: &[u8]) -> Vec<u8> {
        let len = 9 + contents.len();
        let mut bytes = vec![id, 0xb0 | (len >> 8) as u8, len as u8];
        bytes.extend(number.to_be_bytes());
        bytes.extend([0xc1, 0, 0]);
        bytes.extend(contents);
        bytes.extend(crc(&bytes).to_be_bytes());
        bytes.insert(0, 0);
        bytes
    }

    #[test]
    fn programme_tables_require_continuity_and_an_intact_crc() {
        assert_eq!(crc(b"123456789"), 0x0376_e6e7);
        let pat = table(0, 1, &[0, 7, 0xe1, 0]);
        for split in 2..pat.len() {
            let a = packet(0, true, 15, &pat[..split]);
            let mut b = packet(0, false, 0, &pat[split..]);
            let data = [a, b].concat();
            assert_eq!(
                window(&data).section(0, 0, None).unwrap(),
                pat[1..pat.len() - 4]
            );
            b[3] += 1;
            assert!(window(&[a, b].concat()).section(0, 0, None).is_none());
            b[3] -= 1;
            b[187] ^= 1;
            assert!(window(&[a, b].concat()).section(0, 0, None).is_none());
        }
        let mut rest = vec![(pat.len() - 8) as u8];
        rest.extend(&pat[8..]);
        rest.extend([0xff, 0xff]);
        let data = [packet(0, true, 0, &pat[..8]), packet(0, true, 1, &rest)].concat();
        assert!(window(&data).section(0, 0, None).is_some());
    }

    #[test]
    fn programme_selection_skips_radio_and_keeps_its_video_and_audio_together() {
        let pat = table(
            0,
            1,
            &[
                0, 0, 0xe0, 0x10, 0, 3, 0xe0, 0x20, 0, 7, 0xe0, 0x21, 0, 19, 0xe0, 0x22,
            ],
        );
        let radio = table(2, 3, &[0xe0, 90, 0xf0, 0, 0x0f, 0xe0, 90, 0xf0, 0]);
        let one = table(
            2,
            7,
            &[
                0xe0, 101, 0xf0, 0, 6, 0xe0, 102, 0xf0, 3, 0x6a, 1, 0, 2, 0xe0, 101, 0xf0, 0, 6,
                0xe0, 103, 0xf0, 2, 0x59, 0,
            ],
        );
        let two = table(
            2,
            19,
            &[
                0xe0, 150, 0xf0, 0, 0x24, 0xe0, 150, 0xf0, 0, 0x81, 0xe0, 151, 0xf0, 0,
            ],
        );
        let video = [
            0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0, 0, 0, 1, 0xb3, 0x2d, 1, 0xe0, 0x34, 1, 2, 3,
        ];
        let audio = [
            0, 0, 1, 0xbd, 0, 10, 0x80, 0, 0, 0x0b, 0x77, 0x28, 0x19, 0x1e, 0x40, 0xeb,
        ];
        let packets = [
            packet(0, true, 0, &pat),
            packet(0x20, true, 0, &radio),
            packet(0x21, true, 0, &two),
            packet(0x22, true, 0, &two),
            packet(0x21, true, 1, &one),
            packet(101, true, 0, &video[..11]),
            packet(101, false, 1, &video[11..]),
            packet(102, true, 0, &audio),
        ];
        for stride in [188, 192, 204] {
            let mut data = vec![0x55; 8192];
            for p in packets {
                if stride == 192 {
                    data.extend([1, 2, 3, 4]);
                }
                data.extend(p);
                if stride == 204 {
                    data.extend([0; 16]);
                }
            }
            let report =
                super::super::probe(&mut std::io::Cursor::new(&data), data.len() as u64).unwrap();
            assert_eq!(report.video, "MPEG-2");
            assert_eq!((report.width, report.height, report.depth), (720, 480, 8));
            assert_eq!(report.audio.len(), 1);
            assert_eq!(
                (report.audio[0].codec, report.audio[0].channels),
                ("AC-3", 6)
            );
            assert_eq!(report.duration_ms, 0);
        }
    }

    #[test]
    fn damaged_or_encrypted_packets_cannot_supply_a_header() {
        let pes = [0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0, 0, 0, 1, 0xb3];
        let first = packet(72, true, 0, &pes[..7]);
        let second = packet(72, false, 1, &pes[7..]);
        for (offset, mask) in [
            (0, 1),
            (1, 0x80),
            (3, 0x80),
            (3, 0x10),
            (3, 2),
            (4, 0x40),
            (5, 0x80),
        ] {
            let mut damaged = second;
            damaged[offset] ^= mask;
            inspect(window(&[first, damaged].concat()), 72, 1024, |_| {
                panic!("joined broken PES")
            });
        }
        let mut short = pes;
        short[5] = 2;
        assert!(elementary(&short).is_none());
        short[5] = 4;
        assert_eq!(elementary(&short), Some(&[0][..]));
    }

    #[test]
    fn private_streams_need_a_complete_matching_audio_descriptor() {
        assert_eq!(private_audio(&[5, 4, b'D', b'T', b'S', b'1']), Some("DTS"));
        assert_eq!(private_audio(&[0x59, 1, 3, 0x7a, 1, 0]), Some("E-AC-3"));
        for d in [
            &[0x59, 1, 0x6a][..],
            &[0x6a, 9, 0],
            &[5, 4, b'A', b'C', b'-'],
        ] {
            assert_eq!(private_audio(d), None);
        }
        let mut map = vec![0; 12];
        map.extend([0x1b, 0xe0, 100, 0xf0, 0, 6, 0xe0, 102, 0xff, 0xff]);
        assert!(streams(&map, false).is_none());
    }

    fn timed(values: &[u64]) -> Vec<u8> {
        values
            .iter()
            .enumerate()
            .flat_map(|(i, &t)| {
                let mut data = vec![
                    0,
                    0,
                    1,
                    0xe0,
                    0,
                    0,
                    0x80,
                    0x80,
                    5,
                    0x21 | ((t >> 29) as u8 & 14),
                ];
                data.extend((((t >> 14) as u16) | 1).to_be_bytes());
                data.extend((((t << 1) as u16) | 1).to_be_bytes());
                packet(101, true, i as u8, &data)
            })
            .collect()
    }

    fn adaptation_only(pid: u16, counter: u8, reset: bool) -> [u8; 188] {
        let mut p = packet(pid, false, counter, &[]);
        p[3] &= !0x10;
        p[5] = if reset { 0x80 } else { 0 };
        p
    }

    #[test]
    fn timestamps_can_cross_packet_boundaries_and_counter_rollover() {
        let frames = timed(&[0, 3600, 7200]);
        for split in 1..14 {
            let mut bytes = Vec::new();
            for (i, frame) in frames.as_chunks::<188>().0.iter().enumerate() {
                let data = &frame[188 - 14..];
                let counter = 15 + 2 * i as u8;
                bytes.extend(packet(101, true, counter, &data[..split]));
                // No payload, so this packet does not advance the counter.
                bytes.extend(adaptation_only(101, counter, false));
                bytes.extend(packet(101, false, counter + 1, &data[split..]));
            }
            assert_eq!(duration(window(&bytes), None, 101), Some(120));
            bytes[2 * 188 + 3] ^= 1;
            assert_eq!(duration(window(&bytes), None, 101), None);
        }
    }

    #[test]
    fn timestamps_require_the_whole_declared_pes_header() {
        let frames = timed(&[0, 3600, 7200]);
        let mut bytes = Vec::new();
        for (i, frame) in frames.as_chunks::<188>().0.iter().enumerate() {
            let mut header = frame[188 - 14..].to_vec();
            header[8] = 255;
            header.resize(9 + 255, 0xff);
            for (j, part) in header.chunks(90).enumerate() {
                bytes.extend(packet(101, j == 0, (3 * i + j) as u8, part));
            }
        }
        assert_eq!(duration(window(&bytes), None, 101), Some(120));
        bytes.truncate(bytes.len() - 188);
        assert_eq!(duration(window(&bytes), None, 101), None);
    }

    #[test]
    fn adaptation_only_reset_interrupts_only_the_selected_video_clock() {
        let frames = timed(&[0, 3600, 7200, 10800]);
        for (pid, reset, expected) in [
            (101, false, Some(160)),
            (102, true, Some(160)),
            (101, true, None),
        ] {
            let mut bytes = frames[..376].to_vec();
            bytes.extend(adaptation_only(pid, 1, reset));
            bytes.extend(&frames[376..]);
            assert_eq!(duration(window(&bytes), None, 101), expected);
        }
    }

    #[test]
    fn adaptation_only_reset_breaks_incomplete_tables_and_pes_headers() {
        let pat = table(0, 1, &[0, 7, 0xe1, 0]);
        let pes = [0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0, 1];
        for reset in [false, true] {
            let split = |pid, bytes: &[u8]| {
                [
                    packet(pid, true, 0, &bytes[..7]),
                    adaptation_only(pid, 0, reset),
                    packet(pid, false, 1, &bytes[7..]),
                ]
                .concat()
            };
            assert_eq!(
                window(&split(0, &pat)).section(0, 0, None).is_some(),
                !reset
            );
            let mut found = false;
            inspect(window(&split(101, &pes)), 101, 64, |p| {
                found = p == [1];
                found
            });
            assert_eq!(found, !reset);
        }
    }

    #[test]
    fn time_uses_presentation_order_and_unwraps_the_video_clock() {
        let origin = (1u64 << 33) - 7200;
        let bytes = timed(&[origin, origin + 10800, origin + 3600, origin + 7200]);
        assert_eq!(duration(window(&bytes), None, 101), Some(160));
        assert_eq!(duration(window(&bytes), None, 102), None);
        let tail = timed(&[origin + 889200, origin + 896400, origin + 892800]);
        assert_eq!(
            duration(window(&bytes), Some(window(&tail)), 101),
            Some(10_000)
        );
    }

    #[test]
    fn damaged_clocks_or_unstable_intervals_leave_duration_unset() {
        for times in [
            &[0, 3600][..],
            &[0, 3600, 9000],
            &[0, 3600, 7200, 90000],
            &[1, 1, 1],
        ] {
            assert_eq!(duration(window(&timed(times)), None, 101), None);
        }
        for (offset, mask) in [
            (5, 0x80),
            (187, 1),
            (185, 1),
            (183, 1),
            (183, 0x10),
            (182, 4),
        ] {
            let mut bytes = timed(&[0, 3600, 7200]);
            bytes[188 + offset] ^= mask;
            assert_eq!(duration(window(&bytes), None, 101), None);
        }
    }
}
