//! On-demand local media information. No file reads on Slint's event thread,
//! catalogue schema changes or guesses from release names.
mod asf;
mod avi;
mod colour;
mod matroska;
mod mp4;
mod mpeg;
mod transport;

use crate::Core::{
    media_identity,
    models::{FileFingerprint, format_file_size, library_path},
};
use std::{
    io::{Read, Seek},
    path::Path,
};

/// Empty strings and zero-valued measurements mean "not reported".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Media {
    pub(crate) container: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) video: String,
    pub(crate) audio: Vec<AudioTrack>,
    pub(crate) depth: u32,
    pub(crate) range: String,
    pub(crate) duration_ms: u64,
    pub(crate) video_bps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioTrack {
    codec: &'static str,
    channels: u32,
}

impl Media {
    // Retain the first occurrence of each combination in file order.
    fn add_audio(&mut self, codec: &'static str, channels: u32) {
        let track = AudioTrack { codec, channels };
        if (!codec.is_empty() || channels != 0) && !self.audio.contains(&track) {
            self.audio.push(track);
        }
    }
}

// The high-profile extension follows the SPS and PPS lists. Some encoders
// omit it, leaving the component depth in the sequence parameters alone.
fn avc_depth(h: &[u8]) -> Option<u32> {
    if h.len() < 7 || h.len() > colour::MAX_CONFIG || h[0] != 1 {
        return None;
    }
    match h[1] {
        66 | 77 | 88 => return Some(8),
        100 | 110 | 122 | 144 | 244 => {}
        _ => return None,
    }
    let mut rest = &h[5..];
    for mask in [31, 255] {
        let count = *rest.first()? & mask;
        rest = &rest[1..];
        for _ in 0..count {
            let n = u16::from_be_bytes(rest.get(..2)?.try_into().ok()?);
            rest = rest.get(2 + usize::from(n)..)?;
        }
    }
    if rest.is_empty() {
        return colour::avc_sps_depth(h);
    }
    (rest.len() >= 4 && rest[1] & 0xf8 == 0xf8 && (rest[1] & 7) <= 6)
        .then(|| 8 + u32::from(rest[1] & 7))
}

fn probe<R: Read + Seek>(input: &mut R, len: u64) -> Option<Media> {
    let mut header = [0u8; 12];
    input.read_exact(&mut header).ok()?;
    input.rewind().ok()?;
    // A fragmented movie can have thousands of small headers separated by
    // media data. Limit incidental read-ahead at each of those offsets.
    let mut buffered = match &header[4..8] {
        b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" => {
            std::io::BufReader::with_capacity(512, input)
        }
        _ => std::io::BufReader::new(input),
    };
    let input = &mut buffered;
    match &header[..4] {
        b"\x1a\x45\xdf\xa3" => matroska::probe(input, len),
        b"RIFF" => avi::probe(input, len),
        _ if crate::Core::signature::ASF_HEADER.starts_with(&header) => asf::probe(input, len),
        _ => mpeg::probe(input, len, &header)
            .or_else(|| mp4::probe(input, len))
            .or_else(|| transport::probe(input, len)),
    }
}

/// Read only the selected, unchanged local file. A replaced file must
/// not supply technical details for an older entry at the same location.
fn inspect(folder: &Path, key: &str, expected: FileFingerprint) -> Option<(Media, u64)> {
    let path = library_path(folder, key);
    let target = media_identity::playable(folder, &path).ok()?;
    let mut file = media_identity::read_options().open(&target).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || expected
            .object
            .is_some_and(|k| media_identity::file_key(&file).ok() != Some(k))
    {
        return None;
    }
    if expected.modified_unix_secs != 0
        && FileFingerprint::from_metadata(meta.len(), meta.modified().ok()?)
            != expected.content_stamp()
    {
        return None;
    }
    if !expected.is_unknown() && expected.size_bytes != meta.len() {
        return None;
    }
    // Even when the container is unsupported, the verified file
    // handle can still supply its length. Keep the final checks below.
    let media = probe(&mut file, meta.len()).unwrap_or_default();
    let end = file.metadata().ok()?;
    (end.len() == meta.len() && end.modified().ok() == meta.modified().ok())
        .then_some((media, meta.len()))
}

#[derive(Clone, Default, Debug)]
pub(crate) struct Report {
    pub(crate) note: String,
    pub(crate) rows: Vec<(&'static str, String)>,
    pub(crate) measured_size: Option<u64>,
}

impl Report {
    // The standalone Info page shows size beside the title. The series
    // card uses the size from this same verified read alongside the rows.
    pub(crate) fn with_size(mut self) -> Self {
        if let Some(size) = self.measured_size.take() {
            self.rows
                .insert(0, ("File Size", format_file_size(u128::from(size))));
        }
        self
    }
}

fn duration(ms: u128) -> String {
    if ms < 1000 {
        return format!("{ms} ms");
    }
    let s = (ms + 500) / 1000;
    if s < 3600 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{} h {:02} min {:02} s", s / 3600, s / 60 % 60, s % 60)
    }
}

fn rate(bps: u128) -> String {
    if bps >= 1_000_000 {
        format!("{:.2} Mb/s", bps as f64 / 1e6)
    } else if bps >= 1000 {
        format!("{:.1} kb/s", bps as f64 / 1000.)
    } else {
        format!("{bps} b/s")
    }
}

/// Both audio rows use the same positions, even if one field is missing.
fn track_values(
    tracks: &[AudioTrack],
    value: impl Fn(&AudioTrack) -> Option<String>,
) -> Option<String> {
    let mut parts: Vec<_> = tracks.iter().take(12).map(value).collect();
    if parts.iter().all(Option::is_none) {
        return None;
    }
    if tracks.len() > parts.len() {
        parts.push(Some(format!("+ {} more", tracks.len() - parts.len())));
    }
    Some(
        parts
            .into_iter()
            .map(|v| v.unwrap_or_else(|| "—".into()))
            .collect::<Vec<_>>()
            .join("   ·   "),
    )
}

pub(crate) fn report(measurement: Option<(Media, u64)>) -> Report {
    let Some((media, size)) = measurement else {
        return Report {
            note: "Technical details are unavailable for this file.".into(),
            ..Default::default()
        };
    };
    let mut report = Report {
        measured_size: Some(size),
        ..Default::default()
    };
    let rows = &mut report.rows;
    if media.duration_ms > 0 {
        rows.push(("Duration", duration(u128::from(media.duration_ms))));
    }
    if !media.container.is_empty() {
        rows.push(("Container", media.container));
    }
    if media.width > 0 && media.height > 0 {
        rows.push(("Resolution", format!("{} × {}", media.width, media.height)));
    }
    if !media.video.is_empty() {
        rows.push(("Video Codec", media.video));
    }
    if media.depth > 0 {
        rows.push(("Colour Depth", format!("{}-bit", media.depth)));
    }
    if !media.range.is_empty() {
        let range = match media.range.as_str() {
            "PQ" => "HDR (PQ)".to_owned(),
            "HLG" => "HDR (HLG)".to_owned(),
            _ => media.range,
        };
        rows.push(("Dynamic Range", range));
    }
    if let Some(codecs) = track_values(&media.audio, |t| {
        (!t.codec.is_empty()).then(|| t.codec.to_owned())
    }) {
        rows.push(("Audio Codec", codecs));
    }
    // A count of six by itself cannot distinguish 5.1 from 6.0.
    if let Some(counts) = track_values(&media.audio, |t| match t.channels {
        0 => None,
        1 => Some("1 channel".into()),
        n => Some(format!("{n} channels")),
    }) {
        rows.push(("Audio Channels", counts));
    }
    if media.video_bps > 0 {
        rows.push(("Video Bitrate", rate(u128::from(media.video_bps))));
    }
    if media.duration_ms > 0 {
        let overall = u128::from(size) * 8_000 / u128::from(media.duration_ms);
        rows.push(("Overall Bitrate", rate(overall)));
    }
    if rows.is_empty() {
        report.note = "Stream details are unavailable for this file.".into();
    }
    report
}

fn measurement(
    folder: &Path,
    root_id: &str,
    key: &str,
    expected: FileFingerprint,
) -> Option<(Media, u64)> {
    media_identity::check_root(folder, root_id).ok()?;
    inspect(folder, key, expected)
}

pub(crate) fn file_report(
    folder: &Path,
    root_id: &str,
    key: &str,
    expected: FileFingerprint,
) -> Report {
    report(measurement(folder, root_id, key, expected))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    pub(crate) fn sample() -> Media {
        Media {
            container: "Matroska".into(),
            width: 1920,
            height: 1080,
            video: "H.264".into(),
            audio: vec![
                AudioTrack {
                    codec: "AAC",
                    channels: 2,
                },
                AudioTrack {
                    codec: "AC-3",
                    channels: 6,
                },
            ],
            depth: 10,
            duration_ms: 1_800_000,
            ..Media::default()
        }
    }

    #[test]
    fn codec_and_channel_rows_keep_matching_pairs_in_file_order() {
        let mut m = Media::default();
        for (name, count) in [("AAC", 6), ("AC-3", 2), ("AAC", 6), ("AAC", 2)] {
            m.add_audio(name, count);
        }
        let rows: BTreeMap<_, _> = report(Some((m, 900))).rows.into_iter().collect();
        assert_eq!(rows["Audio Codec"], "AAC   ·   AC-3   ·   AAC");
        assert_eq!(
            rows["Audio Channels"],
            "6 channels   ·   2 channels   ·   2 channels"
        );
    }

    #[test]
    fn missing_audio_information_does_not_shift_the_next_value() {
        let mut m = Media::default();
        m.add_audio("", 0);
        m.add_audio("AAC", 0);
        let partial = report(Some((m.clone(), 900)));
        assert_eq!(partial.rows, [("Audio Codec", "AAC".into())]);
        m.add_audio("", 1);
        m.add_audio("Opus", 2);
        let rows: BTreeMap<_, _> = report(Some((m, 900))).rows.into_iter().collect();
        assert_eq!(rows["Audio Codec"], "AAC   ·   —   ·   Opus");
        assert_eq!(rows["Audio Channels"], "—   ·   1 channel   ·   2 channels");
    }

    #[test]
    fn both_audio_rows_limit_the_same_set_of_pairs() {
        let mut m = Media::default();
        for n in 1..=14 {
            m.add_audio("PCM", n);
        }
        let rows: BTreeMap<_, _> = report(Some((m, 900))).rows.into_iter().collect();
        for row in ["Audio Codec", "Audio Channels"] {
            assert_eq!(rows[row].split("   ·   ").count(), 13);
            assert!(rows[row].ends_with("   ·   + 2 more"));
        }
        assert!(rows["Audio Channels"].contains("12 channels"));
        assert!(!rows["Audio Channels"].contains("13 channels"));
    }

    #[test]
    fn file_bitrate_does_not_supply_video_bitrate_or_imply_hdr() {
        let rows: BTreeMap<_, _> = report(Some((sample(), 900_000_000)))
            .rows
            .into_iter()
            .collect();
        assert!(!rows.contains_key("File Size"));
        assert_eq!(rows["Overall Bitrate"], "4.00 Mb/s");
        assert_eq!(rows["Audio Codec"], "AAC   ·   AC-3");
        assert_eq!(rows["Audio Channels"], "2 channels   ·   6 channels");
        assert_eq!(rows["Resolution"], "1920 × 1080");
        assert_eq!(rows["Colour Depth"], "10-bit");
        assert!(!rows.contains_key("Video Bitrate"));
        assert!(!rows.contains_key("Dynamic Range"));
    }

    #[test]
    fn selected_episode_shows_its_measured_size_and_the_same_fields_as_episode_info() {
        let media = Media {
            video_bps: 3_000_000,
            range: "PQ".into(),
            ..sample()
        };
        let standalone = report(Some((media, 900_000_000)));
        let selected = standalone.clone().with_size();
        assert!(selected.note.is_empty());
        assert_eq!(selected.rows.len(), 11);
        assert_eq!(
            selected.rows[0],
            ("File Size", format_file_size(900_000_000))
        );
        assert_eq!(selected.rows[1..], standalone.rows);
        let rows: BTreeMap<_, _> = selected.rows.into_iter().collect();
        assert_eq!(rows["Duration"], "30 min 00 s");
        assert_eq!(rows["Dynamic Range"], "HDR (PQ)");
        assert_eq!(rows["Video Bitrate"], "3.00 Mb/s");
        assert_eq!(rows["Overall Bitrate"], "4.00 Mb/s");
    }

    #[test]
    fn selected_episode_with_missing_duration_has_no_overall_bitrate() {
        let media = Media {
            container: "MP4".into(),
            duration_ms: 0,
            video_bps: 3_000_000,
            ..Media::default()
        };
        let selected = report(Some((media, u64::MAX))).with_size();
        assert_eq!(
            selected.rows,
            [
                ("File Size", format_file_size(u128::from(u64::MAX))),
                ("Container", "MP4".into()),
                ("Video Bitrate", "3.00 Mb/s".into()),
            ]
        );
    }

    #[test]
    fn unreadable_headers_keep_only_the_verified_size_and_never_a_replacements_size() {
        use std::fs;
        let root =
            std::env::temp_dir().join(format!("kinochest-probe-size-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let key = "Night.mkv";
        let path = root.join(key);
        let id = media_identity::root_id(&root).unwrap();
        for (contents, label) in [(vec![], "0 B"), (vec![0u8; 512], "512 B")] {
            fs::write(&path, contents).unwrap();
            let fp = crate::Core::scanner::compute_fingerprint(&path).unwrap();
            let expected = FileFingerprint::default().with_object(fp.object);
            let report = file_report(&root, &id, key, expected);
            assert!(report.rows.is_empty() && !report.note.is_empty());
            assert_eq!(
                report
                    .measured_size
                    .map(|bytes| format_file_size(bytes.into()))
                    .as_deref(),
                Some(label)
            );
            assert_eq!(report.with_size().rows, [("File Size", label.into())]);
            let changed = FileFingerprint {
                size_bytes: 1024,
                ..fp
            };
            let wrong = fp.with_object(Some([u64::MAX, u64::MAX]));
            for bad in [changed, wrong] {
                let stale = file_report(&root, &id, key, bad);
                assert!(stale.measured_size.is_none());
                assert!(stale.with_size().rows.is_empty());
            }
            assert!(
                file_report(&root, "changed", key, fp)
                    .measured_size
                    .is_none()
            );
        }
        fs::remove_file(path).unwrap();
        assert!(
            file_report(&root, &id, key, FileFingerprint::default())
                .measured_size
                .is_none()
        );
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn unsupported_headers_never_create_placeholder_stream_properties() {
        for buf in [
            b"not a media file".as_slice(),
            b"RIFF\0\0\0\0WAVE",
            b"\x1a\x45\xdf\xa3",
        ] {
            assert!(probe(&mut std::io::Cursor::new(buf), buf.len() as u64).is_none());
        }
        for report in [report(None), report(None).with_size()] {
            assert!(!report.note.is_empty());
            assert!(report.rows.is_empty());
        }
    }
}
