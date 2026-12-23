//! Inspect ISO BMFF movie headers without reading audio or video payloads.
//! Follow only the movie hierarchy and, for fragmented files, the local
//! track runs that describe the selected video.
mod fragments;
use super::{Media, avc_depth, colour};
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;

type Span = Range<u64>;

// Only the selected video's size index is read. Even at 60 fps this
// accommodates over 19 hours while bounding work on a network share.
const MAX_SIZE_INDEX_BYTES: u64 = 16 * 1024 * 1024;

// Defer video metadata and the potentially large size table until the
// preferred track is known. Audio entries keep their original file order.
struct VideoTrack {
    enabled: bool,
    id: Option<u32>,
    tag: [u8; 4],
    entry: Span,
    media: Span,
    table: Span,
}

#[derive(Clone, Copy)]
struct MediaTime {
    scale: u32,
    ticks: u64,
}

impl MediaTime {
    fn millis(self) -> Option<u64> {
        u64::try_from(u128::from(self.ticks) * 1000 / u128::from(self.scale)).ok()
    }

    fn bitrate(self, bytes: u64) -> Option<u64> {
        let bits = u128::from(bytes) * 8 * u128::from(self.scale);
        u64::try_from(bits.checked_div(u128::from(self.ticks))?).ok()
    }
}

struct Reader<'a, R> {
    file: &'a mut R,
    boxes: usize,
    config_bytes: usize,
}

impl<R: Read + Seek> Reader<'_, R> {
    // Absolute seeks discard BufReader's read-ahead even for adjacent
    // boxes. Retain it while walking small headers on network shares.
    fn position_at(&mut self, offset: u64) -> Option<()> {
        let current = self.file.stream_position().ok()?;
        if current != offset {
            if let Ok(delta) = i64::try_from(i128::from(offset) - i128::from(current)) {
                self.file.seek_relative(delta).ok()?;
            } else {
                self.file.seek(SeekFrom::Start(offset)).ok()?;
            }
        }
        Some(())
    }

    fn head<const N: usize>(&mut self, span: &Span) -> Option<[u8; N]> {
        if span.end.checked_sub(span.start)? < N as u64 {
            return None;
        }
        let mut bytes = [0; N];
        self.position_at(span.start)?;
        self.file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn config(&mut self, data: Span) -> Option<Vec<u8>> {
        let len = usize::try_from(data.end - data.start).ok()?;
        self.config_bytes = self.config_bytes.checked_sub(len)?;
        let mut payload = vec![0; len];
        self.position_at(data.start)?;
        self.file.read_exact(&mut payload).ok()?;
        Some(payload)
    }

    // A zero size extends to the end. Extended sizes include both header words.
    fn next(&mut self, rest: &mut Span) -> Option<([u8; 4], Span)> {
        self.boxes = self.boxes.checked_sub(1)?;
        let h = self.head::<8>(rest)?;
        let mut start = rest.start + 8;
        let end = match u32::from_be_bytes(h[..4].try_into().ok()?) {
            0 => rest.end,
            1 => {
                let n = self.head(&(start..rest.end))?;
                start += 8;
                rest.start.checked_add(u64::from_be_bytes(n))?
            }
            n => rest.start.checked_add(u64::from(n))?,
        };
        if !(start..=rest.end).contains(&end) {
            return None;
        }
        rest.start = end;
        Some((h[4..].try_into().ok()?, start..end))
    }

    fn child(&mut self, mut span: Span, name: &[u8; 4]) -> Option<Span> {
        while let Some((kind, data)) = self.next(&mut span) {
            if &kind == name {
                return Some(data);
            }
        }
        None
    }

    fn time(&mut self, header: Span) -> Option<MediaTime> {
        let (scale, ticks) = match self.head::<1>(&header)?[0] {
            0 => {
                let h = self.head::<20>(&header)?;
                let ticks = u32::from_be_bytes(h[16..20].try_into().ok()?);
                (
                    u32::from_be_bytes(h[12..16].try_into().ok()?),
                    u64::from(if ticks == u32::MAX { 0 } else { ticks }),
                )
            }
            1 => {
                let h = self.head::<32>(&header)?;
                (
                    u32::from_be_bytes(h[20..24].try_into().ok()?),
                    u64::from_be_bytes(h[24..32].try_into().ok()?),
                )
            }
            _ => return None,
        };
        // Unknown duration is encoded as all ones. The timescale is
        // still useful when the actual samples live in movie fragments.
        (scale != 0).then_some(MediaTime {
            scale,
            ticks: if ticks == u64::MAX { 0 } else { ticks },
        })
    }

    fn track(
        &mut self,
        track: Span,
        out: &mut Media,
        selected: &mut Option<VideoTrack>,
    ) -> Option<()> {
        let media = self.child(track.clone(), b"mdia")?;
        let handler = self.child(media.clone(), b"hdlr")?;
        let h = self.head::<12>(&handler)?;
        let info = self.child(media.clone(), b"minf")?;
        let table = self.child(info, b"stbl")?;
        let mut descriptions = self.child(table.clone(), b"stsd")?;
        if self.head::<8>(&descriptions)?[4..8] == [0; 4] {
            return None;
        }
        descriptions.start += 8;
        let (tag, entry) = self.next(&mut descriptions)?;
        match &h[8..12] {
            b"vide" if !selected.as_ref().is_some_and(|v| v.enabled) => {
                let tkhd = self.child(track, b"tkhd");
                let enabled = tkhd
                    .as_ref()
                    .and_then(|h| self.head::<4>(h))
                    .is_some_and(|flags| flags[0] <= 1 && flags[3] & 1 != 0);
                if enabled || selected.is_none() {
                    // Keep the first usable fallback if no track is marked enabled.
                    let header = self.head::<78>(&entry)?;
                    let width = u16::from_be_bytes([header[24], header[25]]);
                    let height = u16::from_be_bytes([header[26], header[27]]);
                    if width != 0 && height != 0 {
                        out.width = width.into();
                        out.height = height.into();
                        let id = tkhd
                            .and_then(|h| {
                                let offset = match self.head::<1>(&h)?[0] {
                                    0 => 12,
                                    1 => 20,
                                    _ => return None,
                                };
                                self.head(&(h.start.checked_add(offset)?..h.end))
                                    .map(u32::from_be_bytes)
                            })
                            .filter(|&id| id != 0);
                        *selected = Some(VideoTrack {
                            id,
                            enabled,
                            tag,
                            entry,
                            media,
                            table,
                        });
                    }
                }
            }
            b"soun" if out.audio.len() < 32 => self.audio(&tag, entry, out)?,
            _ => {}
        }
        Some(())
    }

    fn indexed_bytes(&mut self, mut table: Span) -> Option<u64> {
        let mut sizes = None;
        let mut timing = None;
        while !table.is_empty() {
            let (kind, data) = self.next(&mut table)?;
            match &kind {
                b"stsz" | b"stz2" => {
                    if sizes.replace((data, &kind == b"stz2")).is_some() {
                        return None;
                    }
                }
                b"stts" => timing = Some(data),
                _ => {}
            }
        }
        let (data, compact) = sizes?;
        // A missing last 4-bit sample and a padding nibble occupy the same
        // space. Cross-check compact counts against the timing table.
        if compact && let Some(clock) = timing {
            let h = self.head::<12>(&data)?;
            let count = u32::from_be_bytes(h[8..12].try_into().ok()?);
            if self.timed_samples(clock)? != u64::from(count) {
                return None;
            }
        }
        self.sample_bytes(data, compact)
    }

    fn timed_samples(&mut self, span: Span) -> Option<u64> {
        let h = self.head::<8>(&span)?;
        let mut remaining = u64::from(u32::from_be_bytes(h[4..].try_into().ok()?)) * 8;
        if h[..4] != [0; 4]
            || remaining > MAX_SIZE_INDEX_BYTES
            || remaining != span.end - span.start - 8
        {
            return None;
        }
        let mut total = 0;
        let mut block = [0; 16 * 1024];
        while remaining != 0 {
            let n = remaining.min(block.len() as u64) as usize;
            self.file.read_exact(&mut block[..n]).ok()?;
            for run in block[..n].as_chunks::<8>().0 {
                total += u64::from(u32::from_be_bytes(run[..4].try_into().ok()?));
            }
            remaining -= n as u64;
        }
        Some(total)
    }

    fn sample_bytes(&mut self, span: Span, compact: bool) -> Option<u64> {
        let h = self.head::<12>(&span)?;
        let size = u32::from_be_bytes(h[4..8].try_into().ok()?);
        let count = u64::from(u32::from_be_bytes(h[8..12].try_into().ok()?));
        if h[..4] != [0; 4] {
            return None;
        }
        let bits = match (compact, size) {
            (true, 4 | 8 | 16) => u64::from(size),
            (true, _) => return None,
            (false, 0) => 32,
            (false, n) => return Some(u64::from(n) * count),
        };
        // stz2 stores its field width after three reserved zero bytes.
        // All four widths divide a complete buffer into whole samples.
        let mut remaining = (count * bits).div_ceil(8);
        if remaining > MAX_SIZE_INDEX_BYTES || remaining != span.end - span.start - 12 {
            return None;
        }
        let mut buffer = [0; 16 * 1024];
        let mut total = 0u64;
        while remaining > 0 {
            let n = remaining.min(buffer.len() as u64) as usize;
            let block = &mut buffer[..n];
            self.file.read_exact(block).ok()?;
            remaining -= n as u64;
            match bits {
                4 => {
                    // The first sample occupies the high nibble. Ignore
                    // padding after an odd final sample, even if non-zero.
                    for &b in block.iter() {
                        total += u64::from((b >> 4) + (b & 15));
                    }
                    if remaining == 0 && count % 2 == 1 {
                        total -= u64::from(block[n - 1] & 15);
                    }
                }
                8 => total += block.iter().map(|&v| u64::from(v)).sum::<u64>(),
                16 => {
                    for v in block.as_chunks::<2>().0 {
                        total += u64::from(u16::from_be_bytes(*v));
                    }
                }
                _ => {
                    for v in block.as_chunks::<4>().0 {
                        total += u64::from(u32::from_be_bytes(*v));
                    }
                }
            }
        }
        Some(total)
    }

    fn video(
        &mut self,
        selected: VideoTrack,
        out: &mut Media,
        extensions: Option<Span>,
        tail: Span,
        prior_data: u64,
    ) {
        self.video_description(&selected.tag, selected.entry, out);
        let time = self
            .child(selected.media, b"mdhd")
            .and_then(|m| self.time(m));
        if let Some(mvex) = extensions {
            // A hybrid file's opening movie can describe just its first
            // samples, including an average bitrate for that portion alone.
            let measured = (|| {
                let mut time = time?;
                let initial = self.indexed_bytes(selected.table)?;
                let (bytes, ticks) = fragments::measure(
                    self,
                    mvex,
                    tail,
                    selected.id?,
                    prior_data,
                    initial,
                    time.ticks,
                )?;
                time.ticks = ticks;
                Some((time.millis()?, time.bitrate(bytes)?))
            })();
            (out.duration_ms, out.video_bps) = measured.unwrap_or_default();
        } else if let Some(time) = time {
            if out.duration_ms == 0 {
                out.duration_ms = time.millis().unwrap_or(0);
            }
            if out.video_bps == 0
                && time.ticks != 0
                && let Some(bytes) = self.indexed_bytes(selected.table)
            {
                out.video_bps = time.bitrate(bytes).unwrap_or(0);
            }
        }
    }

    fn video_description(&mut self, tag: &[u8; 4], mut entry: Span, out: &mut Media) -> Option<()> {
        out.video = match tag {
            b"avc1" | b"avc2" | b"avc3" | b"avc4" | b"dva1" | b"dvav" => "H.264",
            b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => "H.265",
            b"vvc1" | b"vvi1" => "H.266",
            b"av01" => "AV1",
            b"mp4v" => "MPEG Video",
            b"vp09" => "VP9",
            b"vp08" => "VP8",
            b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "ProRes",
            b"jpeg" | b"mjpa" | b"mjpb" => "Motion JPEG",
            b"s263" => "H.263",
            _ => "",
        }
        .into();
        let mut decoder_range = None;
        let mut unspecified = true;
        entry.start += 78;
        while let Some((kind, data)) = self.next(&mut entry) {
            match &kind {
                b"esds" if tag == b"mp4v" && data.end - data.start <= 1024 => {
                    let bytes = self.config(data)?;
                    out.video = match decoder_descriptor(&bytes).and_then(|d| d.first()) {
                        Some(0x60..=0x65) => "MPEG-2",
                        Some(0x6a) => "MPEG-1",
                        Some(0x20) => "MPEG-4 Part 2",
                        _ => "MPEG Video",
                    }
                    .into();
                }
                b"btrt" => {
                    let h = self.head::<12>(&data)?;
                    out.video_bps = u64::from(u32::from_be_bytes(h[8..12].try_into().ok()?));
                }
                b"colr" => {
                    let h = self.head::<10>(&data)?;
                    if matches!(&h[..4], b"nclx" | b"nclc") && out.range != "Dolby Vision" {
                        let code = u16::from_be_bytes([h[6], h[7]]);
                        unspecified = matches!(code, 0 | 2);
                        out.range = colour::transfer(code.into()).into();
                    }
                }
                b"dvcC" | b"dvvC" | b"dvwC" if data.end - data.start >= 4 => {
                    out.range = "Dolby Vision".into()
                }
                b"hvcC" => {
                    let h = self.head::<23>(&data)?;
                    if h[0] == 1 && h[17] & 0xf8 == 0xf8 {
                        out.depth = 8 + u32::from(h[17] & 7);
                    }
                    if out.video == "H.265" && data.end - data.start <= colour::MAX_CONFIG as u64 {
                        decoder_range = self
                            .config(data)
                            .and_then(|cfg| colour::from_config(&out.video, &cfg));
                    }
                }
                b"av1C" => {
                    let h = self.head::<4>(&data)?;
                    if h[0] == 0x81 {
                        out.depth = match h[2] & 0x60 {
                            0 => 8,
                            0x40 => 10,
                            0x60 => 12,
                            _ => 0,
                        };
                    }
                }
                b"vpcC" => {
                    let h = self.head::<12>(&data)?;
                    if h[0] == 1 {
                        out.depth = u32::from(h[6] >> 4);
                        if out.range.is_empty() {
                            out.range = colour::transfer(h[8].into()).into();
                        }
                    }
                }
                b"avcC" if data.end - data.start <= 4096 => {
                    let payload = self.config(data)?;
                    out.depth = avc_depth(&payload).unwrap_or(0);
                    if out.video == "H.264" {
                        decoder_range = colour::from_config(&out.video, &payload);
                    }
                }
                _ => {}
            }
        }
        // A later colr or Dolby Vision box must still take precedence.
        if unspecified
            && out.range.is_empty()
            && let Some(range) = decoder_range
        {
            out.range = range.into();
        }
        Some(())
    }

    fn audio(&mut self, tag: &[u8; 4], mut entry: Span, out: &mut Media) -> Option<()> {
        let h = self.head::<28>(&entry)?;
        let mut channels = u32::from(u16::from_be_bytes([h[16], h[17]]));
        let mut codec = match tag {
            b"mp4a" => "MPEG-4 Audio",
            b"alac" => "ALAC",
            b"ac-3" => "AC-3",
            b"ec-3" => "E-AC-3",
            b"ac-4" => "AC-4",
            b"Opus" => "Opus",
            b"fLaC" => "FLAC",
            b"mp3 " | b".mp3" => "MP3",
            b"dtsc" => "DTS",
            b"dtsh" | b"dtsl" => "DTS-HD",
            b"mlpa" => "TrueHD",
            b"twos" | b"sowt" | b"ipcm" | b"fpcm" | b"in24" | b"in32" | b"lpcm" | b"fl32"
            | b"fl64" => "PCM",
            _ => "",
        };
        let offset = match u16::from_be_bytes([h[8], h[9]]) {
            0 => 28,
            1 => 44,
            2 => {
                let h = self.head::<64>(&entry)?;
                channels = u32::from_be_bytes(h[40..44].try_into().ok()?);
                64
            }
            _ => return None,
        };
        let entry_channels = channels;
        // Compressed sample entries can contain a placeholder channel count.
        if matches!(tag, b"mp4a" | b"ac-3" | b"ec-3" | b"Opus") {
            channels = 0;
        }
        entry.start = entry.start.checked_add(offset)?;
        while let Some((kind, data)) = self.next(&mut entry) {
            // QuickTime may put the codec configuration inside one wave
            // container. Only accept the expected child of this audio entry.
            let (kind, data) = if &kind == b"wave" {
                let expected = match tag {
                    b"mp4a" => b"esds",
                    b"alac" => b"alac",
                    b"fLaC" => b"dfLa",
                    b"ac-3" => b"dac3",
                    b"ec-3" => b"dec3",
                    b"Opus" => b"dOps",
                    _ => continue,
                };
                let Some(inner) = self.child(data, expected) else {
                    continue;
                };
                (*expected, inner)
            } else {
                (kind, data)
            };
            match &kind {
                b"esds" if tag == b"mp4a" && data.end - data.start <= 1024 => {
                    let payload = self.config(data)?;
                    if let Some((name, count)) = audio_description(&payload) {
                        codec = name;
                        // Use the entry count for MPEG audio and DTS. AAC has
                        // its own layout and often carries a stereo placeholder.
                        channels = match (name, count) {
                            (_, Some(n)) => n,
                            ("MPEG Audio", None) if entry_channels <= 2 => entry_channels,
                            ("DTS", None) if entry_channels <= 8 => entry_channels,
                            _ => 0,
                        };
                    }
                }
                // A valid lossless decoder configuration overrides the entry
                // count. Keep the entry count if the configuration is absent
                // or incomplete.
                b"alac" if tag == b"alac" => {
                    channels = self.head(&data).and_then(alac_channels).unwrap_or(channels)
                }
                b"dfLa" if tag == b"fLaC" => {
                    channels = self.head(&data).and_then(flac_channels).unwrap_or(channels)
                }
                b"dOps" if tag == b"Opus" && data.end - data.start >= 2 => {
                    channels = self.head::<2>(&data)?[1].into()
                }
                b"dac3" if tag == b"ac-3" && data.end - data.start >= 3 => {
                    channels = ac3_channels(self.head::<3>(&data)?[1] >> 2)
                }
                b"dec3" if tag == b"ec-3" && data.end - data.start >= 5 => {
                    channels = ac3_channels(self.head::<5>(&data)?[3])
                }
                _ => {}
            }
        }
        out.add_audio(codec, if channels <= 128 { channels } else { 0 });
        Some(())
    }
}

// Version and flags followed by the 24-byte ALACSpecificConfig.
fn alac_channels(h: [u8; 28]) -> Option<u32> {
    (h[..4] == [0; 4]
        && h[4..8] != [0; 4] // frame length
        && h[8] == 0 // compatible version
        && matches!(h[9], 16 | 20 | 24 | 32)
        && (1..=8).contains(&h[13])
        && h[24..] != [0; 4]) // sample rate
        .then_some(u32::from(h[13]))
}

// dfLa starts with a full box header and a 34-byte STREAMINFO block.
// Its packed fields begin with the sample rate (20 bits), channel count
// minus one (3 bits) and bit depth minus one (5 bits).
fn flac_channels(h: [u8; 42]) -> Option<u32> {
    let min_block = u16::from_be_bytes([h[8], h[9]]);
    let max_block = u16::from_be_bytes([h[10], h[11]]);
    let packed = u32::from_be_bytes(h[18..22].try_into().ok()?);
    (h[..4] == [0; 4]
        && h[4] & 0x7f == 0
        && h[5..8] == [0, 0, 34]
        && min_block >= 16
        && max_block >= min_block
        && packed >> 12 != 0
        && (packed >> 4) & 31 >= 3)
        .then_some(1 + ((packed >> 9) & 7))
}

fn ac3_channels(bits: u8) -> u32 {
    [2, 1, 2, 3, 3, 4, 4, 5][usize::from((bits >> 1) & 7)] + u32::from(bits & 1)
}

fn descriptor(mut bytes: &[u8], tag: u8) -> Option<&[u8]> {
    if *bytes.first()? != tag {
        return None;
    }
    let mut size = 0;
    for _ in 0..4 {
        bytes = &bytes[1..];
        let n = *bytes.first()?;
        size = (size << 7) | usize::from(n & 127);
        if n & 128 == 0 {
            return bytes.get(1..1 + size);
        }
    }
    None
}
fn decoder_descriptor(data: &[u8]) -> Option<&[u8]> {
    let es = descriptor(data.get(4..)?, 3)?;
    let flags = *es.get(2)?;
    let mut pos = 3;
    if flags & 0x80 != 0 {
        pos += 2;
    }
    if flags & 0x40 != 0 {
        pos += 1 + usize::from(*es.get(pos)?);
    }
    if flags & 0x20 != 0 {
        pos += 2;
    }
    let decoder = descriptor(es.get(pos..)?, 4)?;
    Some(decoder)
}

// AAC-LC channelConfiguration 0 uses a Program Config Element. The
// enclosing sample entry can report a placeholder stereo count.
fn aac_lc_pce_channels(asc: &[u8]) -> Option<u32> {
    let mut bit = 0usize;
    let mut read = |n: usize| -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | u32::from((asc.get(bit / 8)? >> (7 - bit % 8)) & 1);
            bit += 1;
        }
        Some(v)
    };
    if read(5)? != 2 {
        return None;
    }
    let rate = read(4)?;
    if rate > 12 || read(4)? != 0 {
        return None;
    }
    read(1)?; // frameLengthFlag
    if read(1)? != 0 {
        read(14)?;
    }
    read(1)?; // extensionFlag
    read(4)?; // element_instance_tag
    if read(2)? != 1 || read(4)? != rate {
        return None;
    }
    let elements = read(4)? + read(4)? + read(4)?; // front, side and back
    let lfe = read(2)?;
    let associated = read(3)?;
    let coupling = read(4)?;
    for width in [4, 4, 3] {
        if read(1)? != 0 {
            read(width)?;
        }
    }
    let mut channels = lfe;
    for _ in 0..elements {
        channels += 1 + read(1)?; // a single channel or a pair
        read(4)?;
    }
    for _ in 0..lfe + associated {
        read(4)?;
    }
    for _ in 0..coupling {
        read(5)?;
    }
    let comment = bit.div_ceil(8);
    let len = usize::from(*asc.get(comment)?);
    asc.get(comment + 1..comment + 1 + len)?;
    (channels > 0).then_some(channels)
}

// The mp4a sample entry may say "two channels" even for mono or 5.1.
// Read the decoder's AudioSpecificConfig when present.
fn audio_description(data: &[u8]) -> Option<(&'static str, Option<u32>)> {
    let decoder = decoder_descriptor(data)?;
    // Require the complete fixed DecoderConfigDescriptor and an audio stream.
    if decoder.len() < 13 || decoder[1] >> 2 != 5 {
        return None;
    }
    match decoder.first()? {
        0x69 | 0x6b => Some(("MPEG Audio", None)),
        0xa9 => Some(("DTS", None)),
        0x40 | 0x66..=0x68 => {
            let asc = decoder.get(13..).and_then(|v| descriptor(v, 5))?;
            let bits = u16::from_be_bytes(asc.get(..2)?.try_into().ok()?);
            if !matches!(bits >> 11, 1..=6 | 17 | 23 | 29) {
                return None;
            }
            let channels = if (bits >> 7) & 15 == 15 || bits >> 11 == 29 {
                None
            } else {
                match (bits >> 3) & 15 {
                    0 => aac_lc_pce_channels(asc),
                    n @ 1..=6 => Some(n.into()),
                    7 => Some(8),
                    _ => None,
                }
            };
            Some(("AAC", channels))
        }
        _ => None,
    }
}

pub(super) fn probe<R: Read + Seek>(file: &mut R, len: u64) -> Option<Media> {
    let mut r = Reader {
        file,
        boxes: 4096,
        config_bytes: 64 * 1024,
    };
    let mut rest = 0..len;
    let mut prior_data = 0;
    let mut out = Media::default();
    while let Some((kind, mut data)) = r.next(&mut rest) {
        match &kind {
            b"ftyp" => {
                let brand = r.head::<8>(&data)?;
                out.container = match &brand[..4] {
                    b"qt  " => "QuickTime",
                    t if t.starts_with(b"3gp") => "3GP",
                    t if t.starts_with(b"3g2") => "3G2",
                    _ => "MP4",
                }
                .into();
            }
            b"mdat" => prior_data += data.end - data.start,
            b"moov" => {
                if out.container.is_empty() {
                    out.container = "ISO BMFF".into();
                }
                let mut selected = None;
                let mut extensions = None;
                while let Some((name, child)) = r.next(&mut data) {
                    match &name {
                        b"mvhd" => {
                            out.duration_ms = r.time(child).and_then(MediaTime::millis).unwrap_or(0)
                        }
                        b"mvex" => extensions = Some(child),
                        b"trak" => {
                            r.track(child, &mut out, &mut selected);
                        }
                        _ => {}
                    }
                }
                r.video(selected?, &mut out, extensions, rest, prior_data);
                return Some(out);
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

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((8 + body.len()) as u32).to_be_bytes()[..], kind, body].concat()
    }

    fn track(handler: &[u8; 4], codec: &[u8; 4], body: &[u8]) -> Vec<u8> {
        track_with_index(handler, codec, body, &[], &[])
    }

    fn track_with_index(
        handler: &[u8; 4],
        codec: &[u8; 4],
        body: &[u8],
        header: &[u8],
        index: &[u8],
    ) -> Vec<u8> {
        let h = atom(b"hdlr", &[&[0; 8][..], handler].concat());
        let entry = atom(codec, body);
        let table = atom(b"stsd", &[&1u64.to_be_bytes()[..], &entry].concat());
        let info = atom(b"minf", &atom(b"stbl", &[table.as_slice(), index].concat()));
        atom(b"trak", &atom(b"mdia", &[header, &h, &info].concat()))
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn measurements(bytes: &[u8]) -> (u64, u64) {
        let media = probe(&mut Cursor::new(bytes), bytes.len() as u64).unwrap();
        assert_eq!((media.width, media.height), (320, 180));
        assert_eq!(media.video, "H.264");
        (media.duration_ms, media.video_bps)
    }

    fn movie(
        movie_ticks: u32,
        scale: u32,
        media_ticks: u32,
        index: &[u8],
        fragmented: bool,
    ) -> Vec<u8> {
        let mut entry = vec![0; 78];
        entry[24..28].copy_from_slice(&[1, 64, 0, 180]);
        let time = atom(b"mdhd", &words(&[0, 0, 0, scale, media_ticks]));
        let video = track_with_index(b"vide", b"avc1", &entry, &time, index);
        let tkhd = atom(b"tkhd", &words(&[0x01000001, 0, 0, 0, 0, 9]));
        let mut children = atom(b"mvhd", &words(&[0, 0, 0, 1000, movie_ticks]));
        children.extend(atom(b"trak", &[tkhd.as_slice(), &video[8..]].concat()));
        if fragmented {
            let audio = atom(b"trex", &words(&[0, 5, 1, 1000, 100, 0]));
            let video = atom(b"trex", &words(&[0, 9, 1, 20, 3, 0]));
            children.extend(atom(b"mvex", &[audio, video].concat()));
        }
        atom(b"moov", &children)
    }

    #[test]
    fn ordinary_movies_use_the_video_clock_only_for_missing_movie_time() {
        let index = atom(b"stsz", &words(&[0, 787, 1]));
        for t in [0, u32::MAX, 300] {
            let bytes = movie(t, 12_288, 2560, &index, false);
            assert_eq!(
                measurements(&bytes),
                (if t == 300 { 300 } else { 208 }, 30_220)
            );
        }
        assert_eq!(measurements(&movie(0, 0, 2560, &index, false)), (0, 0));
        assert_eq!(
            measurements(&movie(0, 1000, u32::MAX, &index, false)),
            (0, 0)
        );
    }

    #[test]
    fn compact_sizes_use_the_high_nibble_first_and_ignore_the_last_padding() {
        for (bits, data) in [
            (4, vec![0xab, 0xcf]),
            (8, vec![10, 11, 12]),
            (16, vec![0, 10, 0, 11, 0, 12]),
        ] {
            let mut sizes = words(&[0, bits, 3]);
            sizes.extend(data);
            let idx = atom(b"stz2", &sizes);
            assert_eq!(measurements(&movie(0, 1000, 500, &idx, false)), (500, 528));
            sizes.pop();
            assert_eq!(
                measurements(&movie(0, 1000, 500, &atom(b"stz2", &sizes), false)),
                (500, 0)
            );
        }
    }

    #[test]
    fn compact_counts_must_agree_with_the_clock_across_buffer_boundaries() {
        let count = 32769;
        let mut h = words(&[0, 4, count]);
        h.extend(vec![0x24; 16384]);
        h.push(0x6f);
        let check = |data: &[u8]| {
            let indices = [
                atom(b"stz2", data),
                atom(b"stts", &words(&[0, 1, count, 1])),
            ]
            .concat();
            measurements(&movie(0, count, count, &indices, false))
        };
        assert_eq!(check(&h), (1000, (16384 * 6 + 6) * 8));
        for n in [count - 1, count + 1] {
            h[8..12].copy_from_slice(&n.to_be_bytes());
            assert_eq!(check(&h), (1000, 0));
        }
        h[4..8].copy_from_slice(&3u32.to_be_bytes());
        h[8..12].copy_from_slice(&count.to_be_bytes());
        assert_eq!(check(&h), (1000, 0));
    }

    fn initial() -> Vec<u8> {
        movie(0, 1000, 0, &atom(b"stsz", &[0; 12]), true)
    }

    // Two default samples or two explicitly timed samples in one run.
    fn segment(id: u32, start: u64, explicit: bool) -> Vec<u8> {
        let build = |offset| {
            let header = atom(b"tfhd", &words(&[0x20000, id]));
            let time = atom(
                b"tfdt",
                &[&0x01000000u32.to_be_bytes()[..], &start.to_be_bytes()].concat(),
            );
            let run = if explicit {
                words(&[0x01000b01, 2, offset, 7, 4, u32::MAX, 13, 6, 1])
            } else {
                words(&[1, 2, offset])
            };
            let track = atom(b"traf", &[header, time, atom(b"trun", &run)].concat());
            atom(b"moof", &track)
        };
        let offset = build(0).len() as u32 + 8;
        [
            build(offset),
            atom(b"mdat", &vec![0; if explicit { 10 } else { 6 }]),
        ]
        .concat()
    }

    #[test]
    fn fragmented_video_uses_track_defaults_and_per_sample_overrides() {
        let start = 1u64 << 34;
        let movie = [
            initial(),
            segment(9, start, false),
            segment(5, 0, false),
            segment(9, start + 40, true),
        ]
        .concat();
        assert_eq!(measurements(&movie), (60, 2133));
    }

    #[test]
    fn hybrid_movies_include_the_opening_video_samples_exactly_once() {
        let header = movie(47, 1000, 40, &atom(b"stsz", &words(&[0, 3, 2])), true);
        let tail = segment(9, 40, true);
        let complete = [header.clone(), atom(b"mdat", &[0; 6]), tail.clone()].concat();
        assert_eq!(measurements(&complete), (60, 2133));
        assert_eq!(measurements(&[header, tail].concat()), (0, 0));
    }

    #[test]
    fn broken_video_clocks_and_undeclared_tracks_never_shorten_a_movie() {
        for (id, start) in [(9, 39), (9, 41), (9, u64::MAX), (0, 40), (99, 40)] {
            let bytes = [initial(), segment(9, 0, false), segment(id, start, false)].concat();
            assert_eq!(measurements(&bytes), (0, 0));
        }
        let missing = [initial(), segment(99, 0, false), segment(9, 40, false)].concat();
        assert_eq!(measurements(&missing), (0, 0));
    }

    #[test]
    fn a_truncated_run_or_media_extent_cannot_publish_partial_totals() {
        let prefix = [initial(), segment(9, 0, false)].concat();
        let last = segment(9, 40, true);
        for n in 1..last.len() {
            let truncated = [prefix.as_slice(), &last[..n]].concat();
            assert_eq!(measurements(&truncated), (0, 0));
        }
        let run = last.windows(4).position(|tag| tag == b"trun").unwrap();
        for (position, value) in [
            (run + 4, 0x02000b01u32),
            (run + 8, u32::MAX),
            (run + 12, 0),
            (run + 12, u32::MAX),
        ] {
            let mut damaged = last.clone();
            damaged[position..position + 4].copy_from_slice(&value.to_be_bytes());
            assert_eq!(measurements(&[prefix.clone(), damaged].concat()), (0, 0));
        }
    }

    #[test]
    fn an_over_budget_fragment_is_rejected_before_reading_its_body() {
        let mut data = [initial(), segment(9, 0, false)].concat();
        data.extend((16 * 1024 * 1024u32 + 9).to_be_bytes());
        data.extend(b"moof");
        let len = data.len() as u64 + 16 * 1024 * 1024 + 1;
        let mut reader = Cursor::new(&data);
        let media = probe(&mut reader, len).unwrap();
        assert_eq!((media.duration_ms, media.video_bps), (0, 0));
        assert_eq!(reader.position(), data.len() as u64);
    }

    #[test]
    fn feature_length_video_uses_its_own_index_unless_bitrate_is_explicit() {
        let mut header = [0; 20];
        header[12..16].copy_from_slice(&1000u32.to_be_bytes());
        header[16..20].copy_from_slice(&5_400_000u32.to_be_bytes());
        let time = atom(b"mdhd", &header);
        let mut sizes = vec![0; 8];
        sizes.extend(129_600u32.to_be_bytes());
        for _ in 0..64_800 {
            sizes.extend(19_000u32.to_be_bytes());
            sizes.extend(21_000u32.to_be_bytes());
        }
        let mut visual = vec![0; 78];
        visual[24..28].copy_from_slice(&[7, 128, 4, 56]);
        let bitrate = |video: &[u8], time: &[u8], index: &[u8]| {
            let audio =
                track_with_index(b"soun", b"sowt", &[0; 28], time, &atom(b"stsz", &[0; 12]));
            let video = track_with_index(b"vide", b"avc1", video, time, &atom(b"stsz", index));
            let bytes = atom(b"moov", &[audio, video].concat());
            probe(&mut Cursor::new(&bytes), bytes.len() as u64)
                .unwrap()
                .video_bps
        };
        assert_eq!(bitrate(&visual, &time, &sizes), 3_840_000);
        assert_eq!(bitrate(&visual, &time, &sizes[..sizes.len() - 1]), 0);
        header[16..20].fill(0);
        assert_eq!(bitrate(&visual, &atom(b"mdhd", &header), &sizes), 0);
        visual.extend(atom(b"btrt", &3_000_000u128.to_be_bytes()[4..]));
        assert_eq!(bitrate(&visual, &time, &sizes), 3_000_000);
    }

    #[test]
    fn bounds_size_indexes_and_keeps_constant_sizes_independent_of_table_length() {
        let read = |bytes: &[u8], len| {
            let mut stream = Cursor::new(bytes);
            let mut r = Reader {
                file: &mut stream,
                boxes: 0,
                config_bytes: 0,
            };
            (r.sample_bytes(0..len, false), stream.position())
        };
        let mut bytes = vec![0; 8];
        bytes.extend(16_385u32.to_be_bytes());
        bytes.extend(123u32.to_be_bytes().repeat(16_385));
        let len = bytes.len() as u64;
        assert_eq!(read(&bytes, len), (Some(16_385 * 123), len));
        assert_eq!(read(&bytes, len - 1), (None, 12));
        assert_eq!(read(&bytes[..12], len), (None, 12));
        let huge = (MAX_SIZE_INDEX_BYTES / 4 + 1) as u32;
        bytes[8..12].copy_from_slice(&huge.to_be_bytes());
        assert_eq!(read(&bytes, 16 + MAX_SIZE_INDEX_BYTES), (None, 12));
        bytes[4..8].copy_from_slice(&1024u32.to_be_bytes());
        assert_eq!(read(&bytes, 12), (Some(u64::from(huge) * 1024), 12));
    }

    #[test]
    fn quicktime_wave_preserves_aac_and_dolby_channel_counts() {
        let mut visual = vec![0; 78];
        visual[24..28].copy_from_slice(&[7, 128, 4, 56]);
        let mut sound = vec![0; 44];
        sound[9] = 1;
        sound[17] = 2;
        let mut aac = sound.clone();
        aac.extend(atom(
            b"wave",
            &[atom(b"frma", b"mp4a"), atom(b"esds", &AAC_SIX)].concat(),
        ));
        sound.extend(atom(b"wave", &atom(b"dac3", &[0x10, 0x11, 0x40])));
        let movie = atom(
            b"moov",
            &[
                track(b"vide", b"avc1", &visual),
                track(b"soun", b"mp4a", &aac),
                track(b"soun", b"ac-3", &sound),
            ]
            .concat(),
        );
        let m = probe(&mut Cursor::new(&movie), movie.len() as u64).unwrap();
        assert_eq!(
            m.audio
                .iter()
                .map(|t| (t.codec, t.channels))
                .collect::<Vec<_>>(),
            [("AAC", 6), ("AC-3", 2)]
        );
    }

    #[test]
    fn wave_rejects_truncated_mismatched_or_deeper_configuration() {
        for invalid in [
            atom(b"dac3", &[0x10, 0x11, 0x40]),
            atom(b"wave", &atom(b"esds", &AAC_SIX)),
            atom(b"esds", &AAC_SIX)[..20].to_vec(),
        ] {
            let mut entry = vec![0; 44];
            entry[9] = 1;
            entry[17] = 2;
            entry.extend(atom(b"wave", &invalid));
            let mut m = Media::default();
            let mut stream = Cursor::new(&entry);
            let mut reader = Reader {
                file: &mut stream,
                boxes: 32,
                config_bytes: 1024,
            };
            reader
                .audio(b"mp4a", 0..entry.len() as u64, &mut m)
                .unwrap();
            assert_eq!(
                m.audio,
                [super::super::AudioTrack {
                    codec: "MPEG-4 Audio",
                    channels: 0
                }]
            );
        }
    }

    #[test]
    fn reads_movie_after_extended_mdat_and_separates_audio_and_video() {
        let mut header = [0; 32];
        header[0] = 1;
        header[20..24].copy_from_slice(&1000u32.to_be_bytes());
        header[24..].copy_from_slice(&2500u64.to_be_bytes());
        let mut visual = vec![0; 78];
        visual[24..28].copy_from_slice(&[7, 128, 4, 56]);
        let mut cfg = [0; 23];
        cfg[0] = 1;
        cfg[17] = 0xfa;
        visual.extend(atom(b"hvcC", &cfg));
        visual.extend(atom(b"colr", b"nclx\0\x09\0\x10\0\x09\0"));
        visual.extend(atom(b"btrt", &3_000_000u128.to_be_bytes()[4..]));
        let mut audio = vec![0; 28];
        audio[17] = 2;
        audio.extend(atom(b"dac3", &[0x10, 0x3d, 0xe0]));
        let movie = atom(
            b"moov",
            &[
                atom(b"mvhd", &header),
                track(b"soun", b"ac-3", &audio),
                track(b"vide", b"hvc1", &visual),
            ]
            .concat(),
        );
        let mut bytes = atom(b"ftyp", b"qt  \0\0\0\0");
        bytes.extend([0, 0, 0, 1]);
        bytes.extend(b"mdat");
        bytes.extend(24u64.to_be_bytes());
        bytes.extend([0; 8]);
        bytes.extend(movie);
        let media = probe(&mut Cursor::new(&bytes), bytes.len() as u64).unwrap();
        assert_eq!(media.container, "QuickTime");
        assert_eq!((media.width, media.height, media.depth), (1920, 1080, 10));
        assert_eq!(
            (media.video.as_str(), media.range.as_str()),
            ("H.265", "PQ")
        );
        assert_eq!((media.video_bps, media.duration_ms), (3_000_000, 2500));
        assert_eq!(
            media.audio,
            [super::super::AudioTrack {
                codec: "AC-3",
                channels: 6
            }]
        );
        for end in 0..bytes.len() {
            assert!(probe(&mut Cursor::new(&bytes[..end]), end as u64).is_none());
        }
    }

    #[test]
    fn rejects_invalid_sizes_and_limits_work() {
        for bytes in [
            [
                0, 0, 0, 1, b'm', b'o', b'o', b'v', 255, 255, 255, 255, 255, 255, 255, 255,
            ],
            [0, 0, 0, 7, b'f', b'r', b'e', b'e', 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert!(probe(&mut Cursor::new(bytes), 16).is_none());
        }
        let many = atom(b"free", &[]).repeat(50_000);
        let mut stream = Cursor::new(&many);
        assert!(probe(&mut stream, many.len() as u64).is_none());
        assert!(stream.position() <= 8 * 4096);
    }

    #[test]
    fn aac_program_config_overrides_a_placeholder_stereo_entry() {
        // 48 kHz AAC-LC with front, side and back elements and no comment.
        let asc = [0x11, 0x80, 4, 0xc8, 0x44, 0, 0x20, 0, 0xc4, 0];
        let mut esds = AAC_SIX[..26].to_vec();
        esds[5] = 30;
        esds[10] = 25;
        esds[25] = 10;
        esds.extend(asc);
        let mut entry = vec![0; 28];
        entry[17] = 2;
        entry.extend(atom(b"esds", &esds));
        let mut media = Media::default();
        Reader {
            file: &mut Cursor::new(&entry),
            boxes: 10,
            config_bytes: 1024,
        }
        .audio(b"mp4a", 0..entry.len() as u64, &mut media)
        .unwrap();
        assert_eq!((media.audio[0].codec, media.audio[0].channels), ("AAC", 6));
        // Non-zero layout codes take precedence even if extra bytes follow.
        esds[27] = 0x90;
        assert_eq!(audio_description(&esds), Some(("AAC", Some(2))));
    }

    #[test]
    fn aac_program_config_requires_complete_matching_elements_and_comment() {
        let asc = [0x11, 0x80, 4, 0xc4, 1, 0, 0x20, 0, 2, b'o', b'k'];
        assert_eq!(aac_lc_pce_channels(&asc), Some(3));
        for n in 0..asc.len() {
            assert_eq!(aac_lc_pce_channels(&asc[..n]), None);
        }
        for (pos, value) in [(0, 0x09), (1, 0x90), (2, 0), (3, 0x84), (8, 255)] {
            let mut invalid = asc;
            invalid[pos] = value;
            assert_eq!(aac_lc_pce_channels(&invalid), None);
        }
    }

    const AAC_SIX: [u8; 28] = [
        0, 0, 0, 0, 3, 22, 0, 2, 0, 4, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2, 0x11,
        0xb0,
    ];

    #[test]
    fn reads_aac_channel_configuration_from_decoder_descriptor() {
        let data = AAC_SIX;
        assert_eq!(audio_description(&data), Some(("AAC", Some(6))));
        for n in 0..data.len() {
            assert!(audio_description(&data[..n]).is_none());
        }
        assert_eq!(
            avc_depth(&[
                1, 110, 0, 10, 255, 225, 0, 1, 103, 1, 0, 1, 104, 253, 250, 250, 0
            ]),
            Some(10)
        );
        assert_eq!(avc_depth(&[1, 110, 0, 10, 255, 225, 255, 255]), None);
    }

    #[test]
    fn explicit_colour_and_dolby_vision_win_in_either_box_order() {
        let config = atom(b"avcC", super::super::colour::samples::AVC);
        let colr = |code| atom(b"colr", &[b'n', b'c', b'l', b'x', 0, 9, 0, code, 0, 9, 0]);
        let dv = atom(b"dvvC", &[1, 0, 16, 29, 16]);
        let read = |boxes: &[&[u8]]| {
            let mut visual = vec![0; 78];
            visual[24..28].copy_from_slice(&[0, 128, 0, 72]);
            visual.extend(boxes.concat());
            let movie = atom(b"moov", &track(b"vide", b"avc1", &visual));
            let m = probe(&mut Cursor::new(&movie), movie.len() as u64).unwrap();
            assert_eq!(m.depth, 8);
            m.range
        };
        assert_eq!(read(&[&config]), "SDR");
        for (code, expected) in [(2, "SDR"), (16, "PQ"), (18, "HLG")] {
            assert_eq!(read(&[&colr(code), &config]), expected);
            assert_eq!(read(&[&config, &colr(code)]), expected);
        }
        assert_eq!(read(&[&dv, &config, &colr(16)]), "Dolby Vision");
        assert_eq!(read(&[&config, &colr(16), &dv]), "Dolby Vision");
    }

    fn video_track(flags: &[u8], codec: &[u8; 4], width: u16, extra: &[u8], size: u32) -> Vec<u8> {
        let mut picture = vec![0; 78];
        picture[24..26].copy_from_slice(&width.to_be_bytes());
        picture[26..28].copy_from_slice(&720u16.to_be_bytes());
        picture.extend(extra);
        let mut header = [0; 20];
        header[12..16].copy_from_slice(&1000u32.to_be_bytes());
        header[16..].copy_from_slice(&2000u32.to_be_bytes());
        let mut index = vec![0; 4];
        index.extend(size.to_be_bytes());
        index.extend(4u32.to_be_bytes());
        let t = track_with_index(
            b"vide",
            codec,
            &picture,
            &atom(b"mdhd", &header),
            &atom(b"stsz", &index),
        );
        let mut tkhd = flags.to_vec();
        tkhd.resize(if flags.first() == Some(&1) { 96 } else { 84 }, 0);
        atom(b"trak", &[atom(b"tkhd", &tkhd), t[8..].to_vec()].concat())
    }

    #[test]
    fn enabled_video_owns_dimensions_colour_and_bitrate_without_changing_audio() {
        let mut extra = atom(b"avcC", super::super::colour::samples::AVC);
        extra.extend(atom(b"dvvC", &[1, 0, 8, 43]));
        extra.extend(atom(b"btrt", &3_000_000u128.to_be_bytes()[4..]));
        let disabled = video_track(&[0, 0, 0, 2], b"avc1", 320, &extra, 100);
        let mut hvcc = [0; 23];
        hvcc[0] = 1;
        hvcc[17] = 0xfa;
        let config = [
            atom(b"hvcC", &hvcc),
            atom(b"colr", b"nclx\0\x09\0\x10\0\x09\0"),
        ]
        .concat();
        let enabled = video_track(&[1, 0, 0, 3], b"hvc1", 1280, &config, 50000);
        let mut pcm = [0; 28];
        pcm[17] = 2;
        let audio = track(b"soun", b"sowt", &pcm);
        for (first, second) in [(&disabled, &enabled), (&enabled, &disabled)] {
            let data = atom(b"moov", &[first.as_slice(), &audio, second].concat());
            let m = probe(&mut Cursor::new(&data), data.len() as u64).unwrap();
            assert_eq!((m.video.as_str(), m.width, m.height), ("H.265", 1280, 720));
            assert_eq!(
                (m.depth, m.range.as_str(), m.video_bps),
                (10, "PQ", 800_000)
            );
            assert_eq!((m.audio[0].codec, m.audio[0].channels), ("PCM", 2));
        }
    }

    #[test]
    fn track_ties_and_invalid_dimensions_keep_the_first_usable_video() {
        for (first, second, width) in [(2, 2, 640), (3, 3, 640), (2, 3, 0)] {
            let a = video_track(&[0, 0, 0, first], b"avc1", 1280, &[], 1000);
            let b = video_track(&[0, 0, 0, second], b"hvc1", width, &[], 3000);
            let bytes = atom(b"moov", &[a, b].concat());
            let m = probe(&mut Cursor::new(&bytes), bytes.len() as u64).unwrap();
            assert_eq!(
                (m.width, m.video.as_str(), m.video_bps),
                (1280, "H.264", 16_000)
            );
        }
    }

    #[test]
    fn mpeg_and_dts_counts_require_a_matching_audio_descriptor() {
        let read = |object, stream, count: u16| {
            let mut decoder = AAC_SIX[..24].to_vec();
            decoder[5] = 18;
            decoder[10] = 13;
            decoder[11] = object;
            decoder[12] = stream;
            let mut entry = vec![0; 28];
            entry[16..18].copy_from_slice(&count.to_be_bytes());
            entry.extend(atom(b"esds", &decoder));
            let mut m = Media::default();
            Reader {
                file: &mut Cursor::new(&entry),
                boxes: 32,
                config_bytes: 1024,
            }
            .audio(b"mp4a", 0..entry.len() as u64, &mut m)
            .unwrap();
            (m.audio[0].codec, m.audio[0].channels)
        };
        assert_eq!(read(0xa9, 0x15, 6), ("DTS", 6));
        assert_eq!(read(0x6b, 0x15, 1), ("MPEG Audio", 1));
        assert_eq!(read(0x69, 0x15, 2), ("MPEG Audio", 2));
        assert_eq!(read(0xa9, 0x15, 99), ("DTS", 0));
        assert_eq!(read(0x6b, 0x15, 8), ("MPEG Audio", 0));
        for (object, stream) in [(0x40, 0x15), (0xa9, 0x11), (0x6b, 0x11), (0xfe, 0x15)] {
            assert_eq!(read(object, stream, 2), ("MPEG-4 Audio", 0));
        }
    }

    fn lossless_entry(tag: &[u8; 4], kind: &[u8; 4], data: &[u8], wave: bool) -> u32 {
        let mut entry = vec![0; if wave { 44 } else { 28 }];
        entry[9] = u8::from(wave);
        entry[17] = 2;
        let config = atom(kind, data);
        entry.extend(if wave { atom(b"wave", &config) } else { config });
        let mut m = Media::default();
        Reader {
            file: &mut Cursor::new(&entry),
            boxes: 32,
            config_bytes: 1024,
        }
        .audio(tag, 0..entry.len() as u64, &mut m)
        .unwrap();
        m.audio[0].channels
    }

    #[test]
    fn alac_decoder_overrides_stereo_in_mp4_and_quicktime_wave() {
        let mut data = [0; 28];
        data[4..8].copy_from_slice(&4096u32.to_be_bytes());
        data[9..14].copy_from_slice(&[16, 40, 10, 14, 6]);
        data[24..].copy_from_slice(&48000u32.to_be_bytes());
        let read = |bytes: &[u8]| lossless_entry(b"alac", b"alac", bytes, false);
        assert_eq!(read(&data), 6);
        assert_eq!(lossless_entry(b"alac", b"alac", &data, true), 6);
        assert_eq!(lossless_entry(b"fLaC", b"alac", &data, false), 2);
        assert_eq!(read(&data[..27]), 2);
        for (pos, value) in [(0, 1), (8, 1), (9, 0), (13, 0), (13, 9)] {
            let mut invalid = data;
            invalid[pos] = value;
            assert_eq!(read(&invalid), 2);
        }
    }

    #[test]
    fn flac_requires_a_complete_first_streaminfo_block() {
        let mut data = [0; 42];
        data[4..12].copy_from_slice(&[0x80, 0, 0, 34, 0x12, 0, 0x12, 0]);
        data[18..22].copy_from_slice(&[0x0b, 0xb8, 0x0e, 0xf0]);
        let read = |bytes: &[u8]| lossless_entry(b"fLaC", b"dfLa", bytes, false);
        assert_eq!(read(&data), 8);
        assert_eq!(lossless_entry(b"alac", b"dfLa", &data, false), 2);
        assert_eq!(read(&data[..41]), 2);
        for (pos, value) in [(0, 1), (4, 0x81), (7, 33), (8, 0), (10, 1), (21, 0)] {
            let mut invalid = data;
            invalid[pos] = value;
            assert_eq!(read(&invalid), 2);
        }
        data[4] = 0; // more metadata follows
        data[20] = 0; // mono
        assert_eq!(read(&data), 1);
    }
}
