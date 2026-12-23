//! Windows Media (ASF). Inspect only the Header Object. Skip pictures,
//! attachments and unrelated objects by offset, including large padding.
//! Microsoft ASF specification 01.20.05, sections 3.2, 3.3, 3.12 and 9.
use super::{Media, avi, colour};
use crate::Core::signature::ASF_HEADER;
use std::io::{Read, Seek, SeekFrom};

// GUIDs in the byte order used on disk.
const FILE: [u8; 16] = *b"\xa1\xdc\xab\x8c\x47\xa9\xcf\x11\x8e\xe4\x00\xc0\x0c\x20\x53\x65";
const STREAM: [u8; 16] = *b"\x91\x07\xdc\xb7\xb7\xa9\xcf\x11\x8e\xe6\x00\xc0\x0c\x20\x53\x65";
const RATES: [u8; 16] = *b"\xce\x75\xf8\x7b\x8d\x46\xd1\x11\x8d\x82\x00\x60\x97\xc9\xa2\xb2";
const VIDEO: [u8; 16] = *b"\xc0\xef\x19\xbc\x4d\x5b\xcf\x11\xa8\xfd\x00\x80\x5f\x5c\x44\x2b";
const AUDIO: [u8; 16] = *b"\x40\x9e\x69\xf8\x4d\x5b\xcf\x11\xa8\xfd\x00\x80\x5f\x5c\x44\x2b";

fn read<const N: usize>(input: &mut impl Read) -> Option<[u8; N]> {
    let mut buf = [0; N];
    input.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn u32_at(bytes: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("fixed ASF field"))
}

fn duration(data: &[u8; 80]) -> Option<u64> {
    // Broadcast headers don't specify a final duration. Play duration is
    // in 100 ns ticks and includes the initial buffer time in milliseconds.
    if data[64] & 1 != 0 {
        return None;
    }
    let ticks = u64::from_le_bytes(data[40..48].try_into().ok()?);
    let preroll = u64::from_le_bytes(data[56..64].try_into().ok()?);
    (ticks.checked_add(5000)? / 10_000).checked_sub(preroll)
}

fn video(input: &mut impl Read, len: u64, out: &mut Media) -> Option<()> {
    // The format block starts after two encoded dimensions, a reserved
    // byte and the two-byte size of the BITMAPINFOHEADER and codec data.
    if len < 51 {
        return None;
    }
    let h = read::<51>(input)?;
    let (width, height) = (u32_at(&h, 0), u32_at(&h, 4));
    let format = usize::from(u16::from_le_bytes([h[9], h[10]]));
    let bitmap = &h[11..];
    if !(1..=1_000_000).contains(&width)
        || !(1..=1_000_000).contains(&height)
        || format as u64 > len - 11
        || !(40..=format).contains(&(u32_at(bitmap, 0) as usize))
        || bitmap[12..14] != [1, 0]
    {
        return None;
    }
    out.width = width;
    out.height = height;
    out.video = avi::fourcc(&bitmap[16..20]).into();
    // The packed pixel bit count does not describe component precision.
    if matches!(out.video.as_str(), "H.264" | "H.265")
        && (41..=40 + colour::MAX_CONFIG).contains(&format)
    {
        let mut extra = vec![0; format - 40];
        input.read_exact(&mut extra).ok()?;
        colour::read_annex_b_header(&extra, out);
    }
    Some(())
}

fn stream(input: &mut impl Read, size: u64, out: &mut Media) -> Option<usize> {
    let h = read::<54>(input)?;
    let number = usize::from(h[48] & 0x7f);
    let format = u64::from(u32_at(&h, 40));
    let correction = u64::from(u32_at(&h, 44));
    if number == 0 || 54 + format + correction > size {
        return None;
    }
    if h[..16] == VIDEO && out.width == 0 {
        video(input, format, out)?;
        return Some(number);
    }
    if h[..16] == AUDIO && format >= 16 {
        // Read at most the WAVEFORMATEXTENSIBLE prefix. The rest may be
        // codec-specific. A claimed extension must fit inside this stream.
        let mut wave = [0u8; 40];
        let n = format.min(40) as usize;
        input.read_exact(&mut wave[..n]).ok()?;
        if format == 17
            || (format >= 18 && 18 + u64::from(u16::from_le_bytes([wave[16], wave[17]])) > format)
        {
            return None;
        }
        let (name, channels) = avi::wave_format(&wave[..n])?;
        out.add_audio(name, if channels <= 128 { channels } else { 0 });
    }
    None
}

fn stream_rates(input: &mut impl Read, size: u64) -> Option<[u32; 128]> {
    let n = u16::from_le_bytes(read(input)?);
    if n > 127 || 2 + 6 * u64::from(n) > size {
        return None;
    }
    let mut rates = [0; 128];
    for _ in 0..n {
        let record = read::<6>(input)?;
        let number = usize::from(record[0] & 0x7f);
        let rate = u32_at(&record, 2);
        if number != 0 && rate != u32::MAX {
            rates[number] = rate;
        }
    }
    Some(rates)
}

pub(super) fn probe<R: Read + Seek>(file: &mut R, len: u64) -> Option<Media> {
    let header = read::<30>(file)?;
    let end = u64::from_le_bytes(header[16..24].try_into().ok()?);
    let count = u32_at(&header, 24);
    if header[..16] != ASF_HEADER
        || !(30..=len).contains(&end)
        || count > 1024
        || u64::from(count) > (end - 30) / 24
    {
        return None;
    }
    let mut out = Media {
        container: "ASF".into(),
        ..Media::default()
    };
    let mut selected = None;
    let mut rates = None;
    let mut pos = 30;
    for _ in 0..count {
        if end - pos < 24 {
            return None;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let object = read::<24>(file)?;
        let size = u64::from_le_bytes(object[16..24].try_into().ok()?);
        if !(24..=end - pos).contains(&size) {
            return None;
        }
        pos += size;
        let size = size - 24;
        let mut body = file.take(size);
        match object[..16].try_into().ok()? {
            FILE if size >= 80 => out.duration_ms = duration(&read(&mut body)?).unwrap_or(0),
            STREAM => {
                if let Some(number) = stream(&mut body, size, &mut out) {
                    selected = Some(number);
                }
            }
            RATES => rates = stream_rates(&mut body, size),
            _ => {}
        }
    }
    // A WMV can have audio before or after the video. The file-wide
    // maximum bitrate cannot stand in for a stream's average.
    let number = selected?;
    if let Some(rates) = rates {
        out.video_bps = u64::from(rates[number]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn object(id: [u8; 16], bytes: &[u8]) -> Vec<u8> {
        let mut data = id.to_vec();
        data.extend((24 + bytes.len() as u64).to_le_bytes());
        data.extend(bytes);
        data
    }

    fn header(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut body = (objects.len() as u32).to_le_bytes().to_vec();
        body.extend([1, 2]);
        body.extend(objects.concat());
        object(ASF_HEADER, &body)
    }

    fn track(kind: [u8; 16], number: u8, format: &[u8]) -> Vec<u8> {
        let mut body = vec![0; 54];
        body[..16].copy_from_slice(&kind);
        body[40..44].copy_from_slice(&(format.len() as u32).to_le_bytes());
        body[48] = number;
        body.extend(format);
        object(STREAM, &body)
    }

    fn picture(number: u8, codec: &[u8; 4]) -> Vec<u8> {
        let mut data = [0; 51];
        data[..4].copy_from_slice(&640u32.to_le_bytes());
        data[4..8].copy_from_slice(&480u32.to_le_bytes());
        data[8] = 2;
        data[9] = 40;
        data[11] = 40;
        data.copy_within(0..8, 15);
        data[23] = 1;
        data[25] = 24;
        data[27..31].copy_from_slice(codec);
        track(VIDEO, number, &data)
    }

    fn audio(number: u8, tag: u16, channels: u8) -> Vec<u8> {
        let mut wave = [0; 18];
        wave[..2].copy_from_slice(&tag.to_le_bytes());
        wave[2] = channels;
        track(AUDIO, number, &wave)
    }

    fn rates(records: &[(u16, u32)]) -> Vec<u8> {
        let mut bytes = (records.len() as u16).to_le_bytes().to_vec();
        for (id, rate) in records {
            bytes.extend(id.to_le_bytes());
            bytes.extend(rate.to_le_bytes());
        }
        object(RATES, &bytes)
    }

    fn parse(data: &[u8]) -> Option<Media> {
        super::super::probe(&mut Cursor::new(data), data.len() as u64)
    }

    #[test]
    fn windows_media_retains_audio_order_and_excludes_preroll() {
        let mut info = [0; 80];
        info[40..48].copy_from_slice(&(5_403_100u64 * 10_000).to_le_bytes());
        info[56..64].copy_from_slice(&3100u64.to_le_bytes());
        info[76..80].copy_from_slice(&8_192_000u32.to_le_bytes());
        let bytes = header(&[
            object(FILE, &info),
            audio(1, 0x161, 2),
            picture(2, b"WMV3"),
            audio(3, 0x2000, 6),
            audio(4, 0x161, 2),
        ]);
        let m = parse(&bytes).unwrap();
        assert_eq!((m.container.as_str(), m.video.as_str()), ("ASF", "WMV 9"));
        assert_eq!((m.width, m.height, m.duration_ms), (640, 480, 5_400_000));
        assert_eq!((m.depth, m.video_bps, m.range.as_str()), (0, 0, ""));
        let tracks: Vec<_> = m.audio.iter().map(|t| (t.codec, t.channels)).collect();
        assert_eq!(tracks, [("WMA", 2), ("AC-3", 6)]);
    }

    #[test]
    fn windows_media_uses_only_the_first_video_streams_own_average() {
        let first = picture(7, b"WVC1");
        let second = picture(1, b"WMV2");
        let audio = audio(2, 0x161, 2);
        let rates_object = rates(&[(2, 128_000), (1, 450_000), (7, 2_100_000)]);
        for objects in [
            vec![
                rates_object.clone(),
                first.clone(),
                audio.clone(),
                second.clone(),
            ],
            vec![first.clone(), audio.clone(), second.clone(), rates_object],
        ] {
            let m = parse(&header(&objects)).unwrap();
            assert_eq!((m.video.as_str(), m.video_bps), ("VC-1", 2_100_000));
        }
        for bad in [
            rates(&[(1, 4000)]),
            rates(&[(0, 9000), (2, 192_000)]),
            rates(&[(7, u32::MAX)]),
            object(RATES, &[1, 0, 7, 0, 1]),
            object(RATES, &[255, 255]),
        ] {
            let m = parse(&header(&[first.clone(), bad, audio.clone()])).unwrap();
            assert_eq!((m.video_bps, m.audio.len()), (0, 1));
        }
    }

    #[test]
    fn unfinished_streams_and_invalid_times_keep_confirmed_fields() {
        for (ticks, preroll, flags) in [
            (0u64, 3100u64, 0),
            (1_000, 100, 0),
            (u64::MAX, 0, 0),
            (30_000_000, 0, 1),
        ] {
            let mut file = [0; 80];
            file[40..48].copy_from_slice(&ticks.to_le_bytes());
            file[56..64].copy_from_slice(&preroll.to_le_bytes());
            file[64] = flags;
            let m = parse(&header(&[object(FILE, &file), picture(1, b"WMV1")])).unwrap();
            assert_eq!((m.duration_ms, m.video.as_str()), (0, "WMV 7"));
        }
    }

    #[test]
    fn asf_header_and_object_extents_bound_all_reads() {
        let data = header(&[picture(1, b"WMV2"), audio(2, 0x55, 2)]);
        for n in 0..data.len() {
            assert!(parse(&data[..n]).is_none(), "prefix {n}");
        }
        for (at, length) in [(16, 29u64), (16, u64::MAX), (46, 23), (46, u64::MAX)] {
            let mut damaged = data.clone();
            damaged[at..at + 8].copy_from_slice(&length.to_le_bytes());
            assert!(parse(&damaged).is_none());
        }
        let mut wrong = data.clone();
        wrong[15] ^= 1;
        assert!(parse(&wrong).is_none());
        let mut excessive = vec![object([0; 16], &[]); 1024];
        excessive.push(picture(1, b"WMV2"));
        assert!(parse(&header(&excessive)).is_none());
    }

    #[test]
    fn invalid_stream_lengths_never_consume_the_next_stream() {
        assert!(parse(&header(&[audio(1, 0x161, 2)])).is_none());
        assert!(parse(&header(&[picture(0, b"WMV1")])).is_none());
        let mut bad = picture(1, b"WMV2");
        bad[24 + 54 + 9] = 41;
        assert!(parse(&header(&[bad.clone()])).is_none());
        let mut truncated = audio(3, 0x161, 2);
        truncated[24 + 54 + 16] = 20;
        let mut overflow = audio(4, 0x161, 2);
        overflow[24 + 40..24 + 44].copy_from_slice(&u32::MAX.to_le_bytes());
        let bytes = header(&[
            bad,
            truncated,
            overflow,
            picture(2, b"????"),
            audio(5, 0x55, 1),
        ]);
        let m = parse(&bytes).unwrap();
        assert!(m.video.is_empty());
        assert_eq!(m.width, 640);
        assert_eq!(m.audio.len(), 1);
        assert_eq!((m.audio[0].codec, m.audio[0].channels), ("MP3", 1));
    }

    #[test]
    fn windows_media_skips_padding_and_stops_before_the_packets() {
        let mut data = header(&[object([0; 16], &vec![0x55; 65536]), picture(1, b"WMV2")]);
        let boundary = data.len() as u64;
        data.extend(header(&[audio(2, 0x161, 6)]));
        let mut file = Cursor::new(&data);
        let m = probe(&mut file, data.len() as u64).unwrap();
        assert!(m.audio.is_empty());
        assert_eq!(file.position(), boundary);
    }
}
