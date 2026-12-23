//! MPEG programme streams and standalone MPEG-1/2 video. Follow declared
//! packet lengths so that padding, subtitles and DVD navigation packets can
//! never supply a video sequence or an audio frame.
use super::{Media, colour, transport};
use std::io::{Read, Seek, SeekFrom};

const BUDGET: usize = 2 * 1024 * 1024;
const MIDDLE: usize = 128 * 1024;
const SAMPLE: usize = (BUDGET - MIDDLE) / 2;
const CLOCK: i64 = 1 << 33;

fn word(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

// Start codes in elementary video are separate from the packet layer.
fn units(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let prefix = |p: &[u8]| p.windows(3).position(|w| w == [0, 0, 1]);
    data = prefix(data).map_or(&[], |i| &data[i + 3..]);
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let n = prefix(data).unwrap_or(data.len());
        let unit = &data[..n];
        data = data.get(n + 3..).unwrap_or_default();
        Some(unit)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sequence {
    codec: &'static str,
    width: u32,
    height: u32,
    depth: u32,
    range: &'static str,
    // Frames per second, as an exact fraction.
    rate: (u64, u64),
}

fn sequence(p: &[u8]) -> Option<Sequence> {
    let h = p.get(..8)?;
    let width = u32::from(word(h) >> 4);
    let height = u32::from(word(&h[1..]) & 0xfff);
    if width == 0 || height == 0 || !(1..=14).contains(&(h[3] >> 4)) || h[6] & 32 == 0 {
        return None;
    }
    let rate = match h[3] & 15 {
        1 => (24000, 1001),
        2 => (24, 1),
        3 => (25, 1),
        4 => (30000, 1001),
        5 => (30, 1),
        6 => (50, 1),
        7 => (60000, 1001),
        8 => (60, 1),
        _ => return None,
    };
    // Either or both optional quantisation matrices can follow.
    let end = if h[7] & 2 != 0 { 72 } else { 8 };
    p.get(..end + 64 * usize::from(p.get(end - 1)? & 1))?;
    Some(Sequence {
        codec: "MPEG-1",
        width,
        height,
        depth: 8,
        range: "",
        rate,
    })
}

impl Sequence {
    fn extension(&mut self, p: &[u8]) -> Option<()> {
        match p.first()? >> 4 {
            1 => {
                let e = p.get(..6)?;
                if self.codec != "MPEG-1" || e[1] & 6 == 0 || e[3] & 1 == 0 {
                    return None;
                }
                self.codec = "MPEG-2";
                self.width |= u32::from((word(&e[1..]) >> 7) & 3) << 12;
                self.height |= u32::from((e[2] >> 5) & 3) << 12;
                self.rate.0 *= 1 + u64::from((e[5] >> 5) & 3);
                self.rate.1 *= 1 + u64::from(e[5] & 31);
            }
            2 if self.codec == "MPEG-2" && p[0] & 1 != 0 && p.len() >= 8 && p[5] & 2 != 0 => {
                self.range = colour::transfer(p[2].into());
            }
            _ => {}
        }
        Some(())
    }
}

// The pack version alone does not identify the video codec. MPEG-1 packs
// can carry MPEG-2 video, and a programme stream can also carry AVC.
fn video(data: &[u8]) -> Option<Sequence> {
    let mut seq = None;
    for u in units(data) {
        match u {
            [0xb3, p @ ..] if seq.is_none() => seq = Some(sequence(p)?),
            [0xb5, p @ ..] if seq.is_some() => seq.as_mut()?.extension(p)?,
            [0x00 | 0xb8 | 0xb3, ..] if seq.is_some() => break,
            [0x27 | 0x47 | 0x67, ..] | [0x42, 1, ..] if seq.is_none() => {
                let codec = if u[0] == 0x42 { "H.265" } else { "H.264" };
                if let Some((width, height, depth, range)) = colour::sequence_info(codec, u) {
                    return Some(Sequence {
                        codec,
                        width,
                        height,
                        depth,
                        range: range.unwrap_or_default(),
                        rate: (0, 1),
                    });
                }
            }
            _ => {}
        }
    }
    seq
}

// Validate the marker bits before accepting a pack or resynchronising in
// the closing sample. Return the offset after any MPEG-2 stuffing bytes.
fn pack(p: &[u8]) -> Option<usize> {
    if !p.starts_with(&[0, 0, 1, 0xba]) {
        return None;
    }
    let b = p.get(4..)?;
    if b.len() >= 8 && b[0] & 0xf1 == 0x21 && b[2] & b[4] & b[7] & 1 != 0 && b[5] & 0x80 != 0 {
        return Some(12);
    }
    if b.len() < 10 || b[0] & 0xc4 != 0x44 || b[2] & b[4] & 4 == 0 || b[5] & 1 == 0 || b[8] & 3 != 3
    {
        return None;
    }
    let end = 14 + usize::from(b[9] & 7);
    p.get(14..end)?.iter().all(|&x| x == 0xff).then_some(end)
}

pub(super) fn timestamp(p: &[u8], tag: u8) -> Option<i64> {
    let t = p.get(..5)?;
    if t[0] >> 4 != tag || t[0] & t[2] & t[4] & 1 == 0 {
        return None;
    }
    Some(
        (i64::from(t[0] & 14) << 29)
            | (i64::from(word(&t[1..]) >> 1) << 15)
            | i64::from(word(&t[3..]) >> 1),
    )
}

// Decode only the optional header of a single bounded audio/video packet.
// MPEG-1 uses stuffing bytes and an optional buffer field. MPEG-2 gives an
// explicit header length. Encrypted packets supply no measurements.
fn payload(mut p: &[u8]) -> Option<(&[u8], Option<i64>)> {
    let (flags, header, data) = if p.first()? & 0xc0 == 0x80 {
        if p[0] & 0x30 != 0 {
            return None;
        }
        let end = 3 + usize::from(*p.get(2)?);
        (p[1] >> 6, p.get(3..end)?, &p[end..])
    } else {
        let skip = p.iter().take(17).take_while(|&&x| x == 0xff).count();
        if skip > 16 {
            return None;
        }
        p = &p[skip..];
        if p.first()? & 0xc0 == 0x40 {
            p = p.get(2..)?;
        }
        if *p.first()? == 0x0f {
            return Some((&p[1..], None));
        }
        let flags = p[0] >> 4;
        let size = match flags {
            2 => 5,
            3 => 10,
            _ => return None,
        };
        (flags, p.get(..size)?, &p[size..])
    };
    let pts = match flags {
        0 => None,
        2 => Some(timestamp(header, 2)?),
        3 => {
            timestamp(header.get(5..)?, 1)?;
            Some(timestamp(header, 3)?)
        }
        _ => return None,
    };
    Some((data, pts))
}

fn audio(id: u8, p: &[u8]) -> Option<(u8, &'static str, u32)> {
    if id != 0xbd {
        let channels = transport::audio_channels("MPEG Audio", p);
        if channels == 0 {
            return None;
        }
        let codec = match (p[1] >> 1) & 3 {
            1 => "MP3",
            2 => "MP2",
            _ => "MP1",
        };
        return Some((id, codec, channels));
    }
    // DVD private stream 1. Skip the end of the preceding audio frame
    // using the one-based pointer to the first new access unit.
    let h = p.get(..4)?;
    let sub = h[0];
    let offset = usize::from(word(&h[2..]));
    if h[1] == 0 || offset == 0 {
        return None;
    }
    let frame = p.get(3 + offset..)?;
    let codec = match sub {
        0x80..=0x87 => "AC-3",
        0x88..=0x8f => "DTS",
        0xa0..=0xa7 if offset >= 4 && !frame.is_empty() && p[5] & 0xc0 != 0xc0 => {
            return Some((sub, "PCM", 1 + u32::from(p[5] & 7)));
        }
        _ => return None,
    };
    let channels = transport::audio_channels(codec, frame);
    (channels != 0).then_some((sub, codec, channels))
}

#[derive(Default)]
struct Sample {
    video_id: Option<u8>,
    bytes: Vec<u8>,
    pts: Vec<(usize, i64)>,
    audio: Vec<(u8, &'static str, u32)>,
    damaged: bool,
}

fn demux(mut input: &[u8], selected: Option<u8>, at_end: bool) -> Sample {
    let mut order = Vec::new();
    let mut s = Sample {
        video_id: selected,
        ..Sample::default()
    };
    while !input.is_empty() {
        // Packs can be separated by zero-filled sectors on a Video CD.
        let Some(one) = input.iter().position(|&x| x != 0) else {
            break;
        };
        if one < 2 || input[one] != 1 || one + 1 >= input.len() {
            s.damaged = at_end || one + 1 < input.len();
            break;
        }
        input = &input[one - 2..];
        let id = input[3];
        if id == 0xba {
            let Some(end) = pack(input) else {
                s.damaged = at_end || input.len() >= 21;
                break;
            };
            input = &input[end..];
            continue;
        }
        if id == 0xb9 {
            s.damaged = input[4..].iter().any(|&b| b != 0);
            break;
        }
        if id < 0xbb || input.len() < 6 {
            s.damaged = at_end || id < 0xbb;
            break;
        }
        let end = 6 + usize::from(word(&input[4..]));
        let Some(packet) = input.get(6..end) else {
            s.damaged = at_end;
            break;
        };
        input = &input[end..];
        if !matches!(id, 0xbd | 0xc0..=0xef) {
            continue;
        }
        let is_video = id >= 0xe0;
        if is_video && s.video_id.is_some_and(|other| other != id) {
            continue;
        }
        let Some((data, pts)) = payload(packet) else {
            if is_video {
                s.damaged = true;
                break;
            }
            continue;
        };
        if is_video {
            s.video_id = Some(id);
            if let Some(t) = pts {
                s.pts.push((s.bytes.len(), t));
            }
            s.bytes.extend_from_slice(data);
        } else if selected.is_none() && !data.is_empty() {
            // Remember order even when a track starts in mid-frame and
            // only a later packet contains its first usable header.
            let key = if id == 0xbd {
                if !matches!(data[0], 0x80..=0x8f | 0xa0..=0xa7) {
                    continue;
                }
                data[0]
            } else {
                id
            };
            if !order.contains(&key) {
                order.push(key);
            }
            if !s.audio.iter().any(|t| t.0 == key)
                && let Some(track) = audio(id, data)
            {
                s.audio.push(track);
            }
        }
    }
    s.audio
        .sort_by_key(|t| order.iter().position(|&id| id == t.0));
    s
}

// Both transport and programme streams use the same 90 kHz clock. The
// last picture in presentation order can precede the last one in the file.
pub(super) fn clock_duration(mut times: Vec<i64>, two_samples: bool) -> Option<u64> {
    let anchor = *times.first()?;
    for t in &mut times {
        *t = relative(*t, anchor);
    }
    times.sort_unstable();
    times.dedup();
    if times.len() < 3 || times[0] < -90_000 {
        return None;
    }
    let mut intervals: Vec<_> = times.windows(2).map(|t| t[1] - t[0]).collect();
    intervals.sort_unstable();
    let step = intervals[intervals.len() / 2];
    if !(1..=90_000).contains(&step) {
        return None;
    }
    // B frames near either sample boundary can leave small holes in the
    // sequence. An isolated large gap is expected between disjoint samples.
    let permitted_gaps = if two_samples {
        (intervals.len() / 4).clamp(1, 5)
    } else {
        0
    };
    if intervals.iter().filter(|&&d| (d - step).abs() > 1).count() > permitted_gaps
        || intervals.iter().filter(|&&d| d > step * 16).count() > usize::from(two_samples)
    {
        return None;
    }
    u64::try_from((times.last()? - times[0] + step + 45) / 90).ok()
}

// A complete stream permits a frame count. Do not count fields as full
// pictures, use a single rate across format changes or assume a repeated
// field has the duration of a normal frame.
fn count_frames(data: &[u8], expected: Sequence) -> Option<u64> {
    let mut seq = None;
    let mut frames = 0u64;
    let mut slices = false;
    let mut coding = false;
    for u in units(data) {
        match u {
            [0xb3, p @ ..] => seq = Some(sequence(p)?),
            [0xb5, p @ ..] if p.first()? >> 4 == 8 => {
                if p.len() < 5 || p[2] & 3 != 3 || p[3] & 2 != 0 {
                    return None;
                }
                coding = true;
            }
            [0xb5, p @ ..] => seq.as_mut()?.extension(p)?,
            [0, p @ ..] => {
                if p.len() < 4
                    || !(1..=4).contains(&((p[1] >> 3) & 7))
                    || seq? != expected
                    || (frames > 0 && !(slices && coding))
                {
                    return None;
                }
                frames += 1;
                coding = expected.codec == "MPEG-1";
                slices = false;
            }
            [1..=0xaf, _, ..] => slices = true,
            [0xba..=0xff, ..] => return None,
            _ => {}
        }
    }
    (frames > 0 && slices && coding).then_some(frames)
}

fn relative(t: i64, origin: i64) -> i64 {
    (t - origin + CLOCK / 2).rem_euclid(CLOCK) - CLOCK / 2
}

// Use the exact sequence rate to convert PTS ticks to picture positions.
// The clock has 90,000 ticks per second, so fractional rates can alternate
// between two adjacent tick counts. Keep the fraction until the last step.
fn picture_at(ticks: i64, rate: (u64, u64)) -> Option<i64> {
    let (num, den) = rate;
    let unit = 90_000 * den;
    let scaled = ticks.unsigned_abs() * num;
    let frame = (scaled + unit / 2) / unit;
    (scaled.abs_diff(frame * unit) <= 2 * num).then_some(ticks.signum() * frame as i64)
}

// Each PTS belongs to the first picture starting in that packet. A packet
// can contain several pictures, and the latest picture in presentation
// order can precede the last packet. Align the last complete groups of
// pictures using their temporal references to include unstamped frames.
fn closing_frame(end: &Sample, seq: Sequence, origin: i64) -> Option<i64> {
    let mut stamps = end.pts.iter().peekable();
    let mut group = None;
    let mut refs = std::collections::BTreeSet::new();
    let mut base = None;
    let mut matches = 0;
    for (offset, h) in end.bytes.windows(6).enumerate() {
        if !h.starts_with(&[0, 0, 1]) {
            continue;
        }
        if h[3] == 0xb8 {
            if refs.last().is_some_and(|&n| n + 1 != refs.len()) {
                return None;
            }
            group = Some(group.unwrap_or(0usize) + refs.len());
            refs.clear();
        } else if h[3] == 0 {
            let mut pts = None;
            while stamps.peek().is_some_and(|&&(at, _)| at <= offset) {
                pts = Some(stamps.next()?.1);
            }
            let Some(start) = group else { continue };
            let index = usize::from(word(&h[4..]) >> 6);
            if !refs.insert(index) {
                return None;
            }
            if let Some(t) = pts {
                let first = picture_at(relative(t, origin), seq.rate)? - (start + index) as i64;
                if base.is_some_and(|old| first != old) {
                    return None;
                }
                base = Some(first);
                matches += 1;
            }
        }
    }
    if matches < 2 || refs.last()? + 1 != refs.len() {
        return None;
    }
    Some(base? + (group? + refs.len()) as i64 - 1)
}

fn mpeg_timing(head: &Sample, tail: Option<&Sample>, seq: Sequence) -> Option<(u64, u64)> {
    let (num, den) = seq.rate;
    let mut positions = std::collections::BTreeSet::new();
    let anchor = head.pts.first().map_or(0, |&(_, t)| t);
    let mut last = 0;
    for &(_, t) in &head.pts {
        let diff = relative(t, anchor);
        if diff < -90_000 || diff < last - 90_000 || !positions.insert(picture_at(diff, seq.rate)?)
        {
            return None;
        }
        last = diff;
    }
    let first = positions.first().copied().unwrap_or(0);
    let frames = if let Some(end) = tail {
        let mut latest = *positions.last()?;
        let start = latest;
        for &(_, t) in &end.pts {
            let pos = picture_at(relative(t, anchor), seq.rate)?;
            if pos <= start || !positions.insert(pos) {
                return None;
            }
            latest = latest.max(pos);
        }
        let final_pos = closing_frame(end, seq, anchor)?;
        if final_pos < latest {
            return None;
        }
        u64::try_from(final_pos - first + 1).ok()?
    } else {
        let n = count_frames(&head.bytes, seq)?;
        if positions.last().is_some_and(|&pos| pos - first >= n as i64) {
            return None;
        }
        n
    };
    let ms = (frames * den * 1000 + num / 2) / num;
    let rate = if tail.is_some() {
        0
    } else {
        head.bytes.len() as u64 * 8 * num / (frames * den)
    };
    Some((ms, rate))
}

// AVC and HEVC packets can carry several pictures with just one timestamp.
// For a complete file, count first slices. Use the unrounded average spacing
// across the whole timestamp span, accepting only points on that frame grid.
fn slice_timing(data: &[u8], codec: &str, mut times: Vec<i64>) -> Option<u64> {
    let count = units(data)
        .filter(|u| match codec {
            "H.264" => u.len() >= 2 && matches!(u[0] & 0x9f, 1 | 5) && u[1] & 0x80 != 0,
            "H.265" => u.len() >= 3 && u[0] < 64 && u[2] & 0x80 != 0,
            _ => false,
        })
        .count() as i64;
    let origin = *times.first()?;
    for t in &mut times {
        *t = relative(*t, origin);
    }
    times.sort_unstable();
    if times.len() < 3 || count < times.len() as i64 || times[0] < -90_000 {
        return None;
    }
    // More than half the packets can contain several pictures. Start
    // with the shortest interval and validate it against every timestamp.
    let intervals = || times.windows(2).map(|w| w[1] - w[0]);
    let step = intervals().min()?;
    if !(1..=90_000).contains(&step) {
        return None;
    }
    let span = times.last()? - times[0];
    let slots: i64 = intervals().map(|dt| (dt + step / 2) / step).sum();
    if !(count - 2..count).contains(&slots) || slots == 0 || span == 0 {
        return None;
    }
    for t in &times {
        let r = (t - times[0]) * slots % span;
        if r.min(span - r) > slots * 2 {
            return None;
        }
    }
    u64::try_from((span * count + slots * 45) / (slots * 90)).ok()
}

fn timing(head: &Sample, tail: Option<Sample>, seq: Sequence) -> Option<(u64, u64)> {
    if head.damaged {
        return None;
    }
    if let Some(end) = &tail
        && (end.damaged || head.pts.len() < 3 || end.pts.len() < 3 || video(&end.bytes)? != seq)
    {
        return None;
    }
    if seq.rate.0 != 0 {
        return mpeg_timing(head, tail.as_ref(), seq);
    }
    let mut times: Vec<_> = head.pts.iter().map(|&(_, t)| t).collect();
    if let Some(end) = tail {
        let anchor = times[0];
        let last = times.iter().map(|&t| relative(t, anchor)).max()?;
        if end.pts.iter().any(|&(_, t)| relative(t, anchor) <= last) {
            return None;
        }
        times.extend(end.pts.iter().map(|&(_, t)| t));
        return Some((clock_duration(times, true)?, 0));
    }
    let ms = slice_timing(&head.bytes, seq.codec, times)?;
    Some((ms, (head.bytes.len() as u64 * 8000).checked_div(ms)?))
}

// Resume only at a validated pack. A random sample can start inside
// video, a navigation block or an unrelated audio stream.
fn resync(bytes: &[u8], selected: Option<u8>, at_end: bool) -> Option<Sample> {
    let at = bytes
        .windows(4)
        .enumerate()
        .find_map(|(i, p)| (p == [0, 0, 1, 0xba] && pack(&bytes[i..]).is_some()).then_some(i))?;
    Some(demux(&bytes[at..], selected, at_end))
}

// An edit can splice two recordings with identical stream IDs and
// dimensions. A reset in the middle must not look like one short clip.
// Some samples have no pack or video timestamp and give no extra evidence.
fn consistent_middle(head: &Sample, mid: &Sample, end: &Sample) -> bool {
    let Some(&(_, anchor)) = head.pts.first() else {
        return false;
    };
    let Some(first) = head.pts.iter().map(|&(_, t)| relative(t, anchor)).max() else {
        return false;
    };
    let Some(last) = end.pts.iter().map(|&(_, t)| relative(t, anchor)).min() else {
        return false;
    };
    let mut previous = first;
    for &(_, t) in &mid.pts {
        let point = relative(t, anchor);
        // Allow for reordering between nearby video frames.
        if point < first - 90_000 || point > last + 90_000 || point < previous - 90_000 {
            return false;
        }
        previous = point;
    }
    !mid.damaged
}

pub(super) fn probe<R: Read + Seek>(input: &mut R, len: u64, header: &[u8]) -> Option<Media> {
    // Avoid treating an MPEG start code as an ISO box size, which can
    // otherwise cause unrelated seeks into the middle of the file.
    let zeros = header.iter().take_while(|&&b| b == 0).count();
    if zeros < 2 || !matches!(&header[zeros..], [] | [1] | [1, 0xba | 0xb3, ..]) {
        return None;
    }
    input.rewind().ok()?;
    let mut buf = vec![0; len.min(16 * 1024) as usize];
    input.read_exact(&mut buf).ok()?;
    let start = buf.iter().position(|&x| x != 0)?.checked_sub(2)?;
    let raw = buf[start..].starts_with(&[0, 0, 1, 0xb3]);
    if !raw {
        pack(&buf[start..])?;
    }
    let complete = len <= BUDGET as u64;
    let read = buf.len();
    buf.resize(if complete { len as usize } else { SAMPLE }, 0);
    input.read_exact(&mut buf[read..]).ok()?;
    let head = if raw {
        Sample {
            bytes: buf,
            ..Sample::default()
        }
    } else {
        demux(&buf[start..], None, complete)
    };
    let seq = video(&head.bytes)?;
    let mut out = Media {
        container: if raw { "MPEG Video" } else { "MPEG-PS" }.into(),
        video: seq.codec.into(),
        width: seq.width,
        height: seq.height,
        depth: seq.depth,
        range: seq.range.into(),
        ..Media::default()
    };
    for &(_, codec, channels) in &head.audio {
        out.add_audio(codec, channels);
    }
    let mut tail = None;
    if !complete {
        // A partial elementary stream has no packet timestamps.
        if raw || input.seek(SeekFrom::Start(len - SAMPLE as u64)).is_err() {
            return Some(out);
        }
        let mut end = vec![0; SAMPLE];
        if input.read_exact(&mut end).is_err() {
            return Some(out);
        }
        let Some(closing) = resync(&end, head.video_id, true) else {
            return Some(out);
        };
        let centre = (len - MIDDLE as u64) / 2;
        let buf = &mut end[..MIDDLE];
        if input.seek(SeekFrom::Start(centre)).is_err() || input.read_exact(buf).is_err() {
            return Some(out);
        }
        if let Some(mid) = resync(buf, head.video_id, false)
            && !consistent_middle(&head, &mid, &closing)
        {
            return Some(out);
        }
        tail = Some(closing);
    }
    // The sequence bitrate can be a ceiling or a variable-rate marker.
    // Only a complete file gives us the selected video's byte count.
    if let Some((ms, bitrate)) = timing(&head, tail, seq) {
        out.duration_ms = ms;
        out.video_bps = bitrate;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const PACK1: &[u8] = &[0, 0, 1, 0xba, 0x21, 0, 1, 0, 1, 0x80, 4, 1];
    const PACK2: &[u8] = &[0, 0, 1, 0xba, 0x44, 0, 4, 0, 4, 1, 0x43, 0x45, 0xfb, 0xf8];
    const SEQ: &[u8] = &[0, 0, 1, 0xb3, 0x16, 1, 0x20, 0x13, 0xff, 0xff, 0xe0, 0x18];
    const EXT: &[u8] = &[0, 0, 1, 0xb5, 0x14, 0x8a, 0, 1, 0, 0];
    const DISPLAY: &[u8] = &[0, 0, 1, 0xb5, 0x2b, 1, 1, 1, 0x05, 0x82, 9, 0];
    const GOP: &[u8] = &[0, 0, 1, 0xb8, 0, 8, 0, 0x40];
    const FRAME: &[u8] = &[0, 0, 1, 0, 0, 0x0f, 0xff, 0xf8, 0, 0, 1, 1, 0x18];
    const MP2: &[u8] = &[0xff, 0xfd, 0xe4, 0xc4];
    const AC3: &[u8] = &[0x80, 1, 0, 1, 0x0b, 0x77, 0x28, 0x19, 0x1e, 0x40, 0xeb];

    fn packet(id: u8, p: &[u8]) -> Vec<u8> {
        let [hi, lo] = u16::try_from(p.len()).unwrap().to_be_bytes();
        [&[0, 0, 1, id, hi, lo][..], p].concat()
    }
    fn pes(id: u8, p: &[u8]) -> Vec<u8> {
        packet(id, &[&[0x80, 0, 0][..], p].concat())
    }
    fn read(bytes: &[u8]) -> Option<Media> {
        super::super::probe(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn programme_packet_boundaries_preserve_video_and_exclude_navigation_and_padding() {
        let video = [SEQ, GOP, FRAME, FRAME, FRAME].concat();
        for i in 1..video.len() {
            let data = [
                PACK2,
                &packet(0xbf, SEQ),
                &pes(0xe2, &video[..i]),
                &pes(0xe3, SEQ),
                &packet(0xbe, &video),
                &pes(0xe2, &video[i..]),
                &pes(0xbd, AC3),
            ]
            .concat();
            let m = read(&data).unwrap();
            assert_eq!(
                (m.container.as_str(), m.video.as_str()),
                ("MPEG-PS", "MPEG-1")
            );
            assert_eq!((m.width, m.height, m.depth), (352, 288, 8));
            assert_eq!(m.duration_ms, 120);
            assert_eq!(m.video_bps, video.len() as u64 * 8000 / 120);
            assert_eq!((m.audio[0].codec, m.audio[0].channels), ("AC-3", 6));
        }
    }

    #[test]
    fn video_codec_comes_from_the_sequence_in_either_pack_version() {
        let data = [SEQ, EXT, DISPLAY, GOP].concat();
        let v1 = packet(0xe0, &[&[0xff, 0x40, 0x01, 0x0f][..], &data].concat());
        for b in [
            [PACK1, &v1].concat(),
            [PACK2, &pes(0xe0, &data)].concat(),
            data,
        ] {
            let m = read(&b).unwrap();
            assert_eq!(
                (m.video.as_str(), m.depth, m.range.as_str()),
                ("MPEG-2", 8, "SDR")
            );
            assert_eq!((m.duration_ms, m.video_bps), (0, 0));
        }
    }

    #[test]
    fn extension_changes_dimensions_and_rate_only_with_its_marker() {
        let mut ext = EXT.to_vec();
        ext[6] = 0xa0;
        ext[9] = 0x21;
        let seq = video(&[SEQ, &ext].concat()).unwrap();
        assert_eq!((seq.width, seq.height, seq.rate), (4448, 4384, (50, 2)));
        ext[7] = 0;
        assert!(video(&[SEQ, &ext].concat()).is_none());
        let mut no_marker = SEQ.to_vec();
        no_marker[10] = 0;
        assert!(read(&no_marker).is_none());
    }

    #[test]
    fn raw_frame_counts_use_exact_rate_and_skip_repeated_fields() {
        let mut header = SEQ.to_vec();
        header[7] = 0x11;
        let bytes = [&header[..], &FRAME.repeat(60)].concat();
        let m = read(&bytes).unwrap();
        assert_eq!(m.container, "MPEG Video");
        assert_eq!(m.duration_ms, 2503);
        assert_eq!(m.video_bps, bytes.len() as u64 * 8 * 24000 / (60 * 1001));
        let mut picture = [0, 0, 1, 0xb5, 0x8f, 0xff, 0xf3, 0x41, 0x80];
        for (flags, ms) in [(0x41, 40), (0x43, 0)] {
            picture[7] = flags;
            let data = [SEQ, EXT, &FRAME[..8], &picture, &FRAME[8..]].concat();
            assert_eq!(read(&data).unwrap().duration_ms, ms);
        }
    }

    #[test]
    fn private_audio_uses_access_unit_offsets_and_keeps_first_track_order() {
        let later = [&[0x80, 1, 0, 3, 0, 0][..], &AC3[4..]].concat();
        let b = [
            PACK2,
            &pes(0xe0, SEQ),
            &pes(0xbd, &[0x80, 0, 0, 0]),
            &pes(0xc0, MP2),
            &pes(0xbd, &later),
            &pes(0xbd, &[0xa0, 1, 0, 4, 12, 1, 0x80, 0]),
            &pes(0xbd, &[0x20, 1, 0, 1, 0, 0]),
            &pes(0xc1, MP2),
        ]
        .concat();
        let m = read(&b).unwrap();
        assert_eq!(
            m.audio
                .iter()
                .map(|t| (t.codec, t.channels))
                .collect::<Vec<_>>(),
            [("AC-3", 6), ("MP2", 1), ("PCM", 2)]
        );
        for n in 0..AC3.len() {
            assert!(audio(0xbd, &AC3[..n]).is_none());
        }
        assert!(audio(0xbd, &[0xa0, 1, 0, 4, 12, 0xc1, 0x80, 0]).is_none());
    }

    #[test]
    fn malformed_or_scrambled_pes_never_reads_into_the_next_packet() {
        for bad in [
            &[0x80, 0, 4][..],
            &[0x90, 0, 0],
            &[0x80, 0x40, 0],
            &[0xff; 17],
            &[0x21, 0, 1],
        ] {
            assert!(payload(bad).is_none());
            assert!(read(&[PACK2, &packet(0xe0, bad), &packet(0xbe, SEQ)].concat()).is_none());
        }
        let b = [
            PACK2,
            &pes(0xe0, &[SEQ, FRAME].concat()),
            &[0, 0, 1, 0xe0, 0xff, 0xff, 0x80, 0, 0],
        ]
        .concat();
        let m = read(&b).unwrap();
        assert_eq!(m.width, 352);
        assert_eq!((m.video_bps, m.duration_ms), (0, 0));
        for n in 0..b.len() {
            let _ = read(&b[..n]);
        }
    }

    #[test]
    fn packet_clocks_validate_both_dts_and_pts_and_allow_rollover() {
        let mut p = [0x80, 0xc0, 10, 0x31, 0, 1, 0, 1, 0x11, 0, 1, 0, 1, 0x77];
        assert_eq!(payload(&p), Some((&[0x77][..], Some(0))));
        for i in [3, 5, 7, 8, 10, 12] {
            p[i] ^= 1;
            assert!(payload(&p).is_none());
            p[i] ^= 1;
        }
        assert_eq!(relative(1800, CLOCK - 1800), 3600);
        assert_eq!(picture_at(3600, (25, 1)), Some(1));
        assert_eq!(picture_at(3700, (25, 1)), None);
    }

    #[test]
    fn ending_uses_group_order_and_counts_pictures_without_timestamps() {
        let seq = video(SEQ).unwrap();
        let mut end = Sample::default();
        end.bytes.extend(GOP);
        for i in [0, 3, 1, 2, 4, 5] {
            if i == 0 || i == 3 {
                end.pts.push((end.bytes.len(), (i + 90) * 3600));
            }
            let mut frame = FRAME.to_vec();
            frame[4] = (i >> 2) as u8;
            frame[5] |= (i as u8 & 3) << 6;
            end.bytes.extend(frame);
        }
        assert_eq!(closing_frame(&end, seq, 0), Some(95));
        end.pts[1].1 += 3600;
        assert_eq!(closing_frame(&end, seq, 0), None);
    }

    #[test]
    fn fractional_and_sparse_slice_clocks_are_checked_against_picture_count() {
        for (n, num, den, ms) in [
            (48, 24000, 1001, 2002),
            (120, 60000, 1001, 2002),
            (50, 25, 1, 2000),
        ] {
            let bytes = [0, 0, 1, 0x41, 0x80, 0, 0, 1, 0x41, 0x40].repeat(n);
            let mut times: Vec<i64> = (0..n as i64)
                .filter(|i| *i != 2 && *i != 7 && *i != n as i64 - 1)
                .map(|i| (i * 90_000 * den + num / 2) / num)
                .collect();
            times.swap(1, 2);
            assert_eq!(slice_timing(&bytes, "H.264", times.clone()), Some(ms));
            times[4] += 50;
            assert_eq!(slice_timing(&bytes, "H.264", times), None);
        }
    }

    #[test]
    fn midpoint_detects_repeated_clocks_without_rejecting_reordered_pictures() {
        let sample = |times: &[i64]| Sample {
            pts: times.iter().map(|&t| (0, t.rem_euclid(CLOCK))).collect(),
            ..Sample::default()
        };
        let head = sample(&[-90_000, -86_400, -82_800]);
        let end = sample(&[900_000, 903_600, 907_200]);
        assert!(consistent_middle(
            &head,
            &sample(&[360_000, 367_200, 363_600]),
            &end
        ));
        assert!(consistent_middle(&head, &sample(&[]), &end));
        for bad in [&[880_000, 884_000, -90_000][..], &[1_100_000], &[-290_000]] {
            assert!(!consistent_middle(&head, &sample(bad), &end));
        }
    }

    #[test]
    fn large_files_do_not_use_partial_payload_for_average_bitrate() {
        let mut b = [PACK2, &pes(0xe0, &[SEQ, GOP, FRAME].concat())].concat();
        b.resize(BUDGET + 1, 0);
        b.extend([PACK2, &pes(0xe1, &[SEQ, GOP, FRAME].concat())].concat());
        let m = read(&b).unwrap();
        assert_eq!(
            (m.width, m.height, m.duration_ms, m.video_bps),
            (352, 288, 0, 0)
        );
        b[..SEQ.len()].copy_from_slice(SEQ);
        let m = read(&b).unwrap();
        assert_eq!(m.container, "MPEG Video");
        assert_eq!((m.duration_ms, m.video_bps), (0, 0));
    }

    #[test]
    fn invalid_packs_and_unrelated_packet_bodies_are_not_movie_headers() {
        let mut b = [
            PACK2,
            &packet(0xbe, SEQ),
            &packet(0xbf, SEQ),
            &pes(0xc0, MP2),
        ]
        .concat();
        assert!(read(&b).is_none());
        b.extend(pes(0xe0, SEQ));
        for i in [4, 6, 8, 9, 12] {
            let mut broken = b.clone();
            broken[i] = 0;
            assert!(read(&broken).is_none());
        }
        assert!(read(&[b"unrelated".as_slice(), &b].concat()).is_none());
        assert!(read(&[&[0; 8192][..], &b].concat()).is_some());
    }
}
