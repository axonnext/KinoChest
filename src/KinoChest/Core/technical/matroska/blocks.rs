//! Bounded fallback for short Matroska and WebM recordings. TrackNumber
//! identifies blocks. The TrackUID used by statistics tags is unrelated.
use super::{CLUSTER, INFO, Media, SEGMENT, TRACKS, colour, get, header, stats, uint, vpx};
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;

pub(super) const MAX_AREA: u64 = 8 * 1024 * 1024;
const MAX_PREFIX: u64 = 128 * 1024;
const MAX_ELEMENTS: usize = 262_144;
const MAX_FRAMES: usize = 65_536;

fn unsigned(data: &[u8]) -> Option<u64> {
    if !(1..=8).contains(&data.len()) {
        return None;
    }
    Some(data.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b)))
}

// Block track numbers are VINT values, including the all-ones value.
// Only an element size uses that value to mean unknown length.
fn number(data: &mut &[u8]) -> Option<u64> {
    let width = data.first()?.leading_zeros() as usize + 1;
    let bytes = data.split_off(..width)?;
    let value = unsigned(bytes)? ^ (1u64 << (width * 7));
    (value != 0).then_some(value)
}

struct Block<'a> {
    bytes: &'a [u8],
    duration: Option<u64>,
    key: bool,
}

struct Scan<'a> {
    remaining: usize,
    track: u64,
    scale: u64,
    bytes: u64,
    prior_cluster: Option<u64>,
    // Presentation timestamp in ticks and any explicit duration in ns.
    frames: Vec<(u64, Option<u64>)>,
    media: &'a mut Media,
    picture_only: bool,
}

impl Scan<'_> {
    // A failed read is distinct from reaching an empty parent. No prefix
    // of a damaged recording may be used for the full-track calculation.
    fn element<'b>(&mut self, data: &mut &'b [u8]) -> Option<(u32, &'b [u8])> {
        self.remaining = self.remaining.checked_sub(1)?;
        let (id, len) = header(data)?;
        let len = usize::try_from(len?).ok()?;
        Some((id, data.split_off(..len)?))
    }

    fn group<'b>(&mut self, mut body: &'b [u8]) -> Option<Block<'b>> {
        let mut block = None;
        let mut duration = None;
        let mut key = true;
        while !body.is_empty() {
            let (id, data) = self.element(&mut body)?;
            match id {
                0xa1 if block.is_none() => block = Some(data),
                0x9b if duration.is_none() => duration = Some(unsigned(data)?),
                0xa1 | 0x9b => return None,
                0xfb => key = false, // ReferenceBlock
                _ => {}
            }
        }
        Some(Block {
            bytes: block?,
            duration,
            key,
        })
    }

    fn block(&mut self, block: Block<'_>, simple: bool) -> Option<()> {
        let mut data = block.bytes;
        if number(&mut data)? != self.track {
            return Some(());
        }
        let offset = i16::from_be_bytes(data.split_off(..2)?.try_into().ok()?);
        let flags = *data.split_off_first()?;
        // Do not count a lace header as media or assume one frame per lace.
        if flags & 0x76 != 0
            || (!simple && flags & 0x81 != 0)
            || (data.is_empty() && (self.media.video != "Theora" || self.bytes == 0))
        {
            return None;
        }
        if self.media.depth == 0
            && block.key
            && (!simple || flags & 0x80 != 0)
            && let Some(depth) = vpx::picture_depth(&self.media.video, &data[..data.len().min(64)])
        {
            self.media.depth = depth;
        }
        if self.picture_only && self.media.depth != 0 {
            return None;
        }
        if self.frames.len() >= MAX_FRAMES {
            return None;
        }
        let duration = match block.duration {
            Some(0) => return None,
            Some(ticks) => Some(ticks.checked_mul(self.scale)?),
            None => None,
        };
        // The Cluster Timestamp can come after a Block. Store signed
        // offsets biased into 0..=65535 until the base timestamp is known.
        self.frames
            .push(((i64::from(offset) - i64::from(i16::MIN)) as u64, duration));
        self.bytes = self.bytes.checked_add(data.len() as u64)?;
        Some(())
    }

    fn cluster(&mut self, mut body: &[u8], unseen: u64) -> Option<()> {
        let first = self.frames.len();
        let mut timestamp = None;
        while !body.is_empty() {
            // For a large VP8/VP9 key frame we need only its prefix.
            // Check that the declared block fits the full Cluster, even
            // if the inspection window ends partway through that block.
            let (id, data) = if unseen != 0 {
                self.remaining = self.remaining.checked_sub(1)?;
                let (id, size) = header(&mut body)?;
                let size = size?;
                if size > body.len() as u64 + unseen {
                    return None;
                }
                let take = if id == 0xa3 {
                    size.min(body.len() as u64)
                } else {
                    size
                };
                (id, body.split_off(..usize::try_from(take).ok()?)?)
            } else {
                self.element(&mut body)?
            };
            match id {
                0xe7 if timestamp.is_none() => timestamp = Some(unsigned(data)?),
                0xe7 | CLUSTER | 0xaf | 0xa1 => return None,
                0xa3 => self.block(
                    Block {
                        bytes: data,
                        duration: None,
                        key: true,
                    },
                    true,
                )?,
                0xa0 => {
                    let group = self.group(data)?;
                    self.block(group, false)?;
                }
                _ => {}
            }
        }
        let base = timestamp?;
        // Check the container clock before sorting individual frames.
        // A normal B-frame may precede the Cluster base in presentation
        // order, but a backward jump between Clusters signals a reset.
        if self.frames.len() != first && self.prior_cluster.replace(base).is_some_and(|t| base < t)
        {
            return None;
        }
        for (t, _) in &mut self.frames[first..] {
            *t = base.checked_add_signed(*t as i64 + i64::from(i16::MIN))?;
        }
        Some(())
    }

    fn parse(&mut self, mut data: &[u8], length: u64) -> Option<()> {
        let outside = length.checked_sub(data.len() as u64)?;
        while !data.is_empty() {
            self.remaining = self.remaining.checked_sub(1)?;
            let (id, len) = header(&mut data)?;
            let len = len?;
            if len > data.len() as u64 + outside {
                return None;
            }
            let available = len.min(data.len() as u64);
            let body = data.split_off(..available as usize)?;
            match id {
                CLUSTER => self.cluster(body, len - available)?,
                // Stray blocks are evidence of a damaged cluster boundary.
                SEGMENT | TRACKS | INFO | 0xa3 | 0xa0 | 0xa1 | 0xaf => return None,
                _ => {}
            }
        }
        (!self.picture_only).then_some(())
    }

    fn span(&mut self, track: &[u8]) -> Option<u64> {
        self.frames.sort_unstable_by_key(|frame| frame.0);
        let first = self.frames.first()?.0;
        let default = match get(track, 0x23e383) {
            Some(value) => Some(unsigned(value)?).filter(|n| *n != 0),
            None => None,
        };
        let nominal = default.or_else(|| {
            if self.media.video == "H.264"
                && self.frames.len() >= 3
                && get(track, 0x23e383).is_none()
            {
                return colour::avc_nominal_ns(get(track, 0x63a2)?);
            }
            None
        });
        let mut regular = nominal.is_some();
        let mut previous = None;
        let mut end = 0;
        let mut known_end = false;
        for (index, &(ticks, explicit)) in self.frames.iter().enumerate() {
            if previous == Some(ticks) {
                return None;
            }
            previous = Some(ticks);
            let start = (ticks - first).checked_mul(self.scale)?;
            // TimestampScale quantises positions in the file. Use exact
            // nanoseconds only when every frame corroborates that cadence.
            if let Some(ns) = nominal {
                let expected = (index as u64).checked_mul(ns)?;
                regular &= start.abs_diff(expected) <= self.scale
                    && explicit.is_none_or(|duration| duration == ns);
            }
            let duration = explicit.or(default);
            known_end = duration.is_some();
            if let Some(duration) = duration {
                end = end.max(start.checked_add(duration)?);
            }
        }
        if regular {
            return nominal?.checked_mul(self.frames.len() as u64);
        }
        (known_end && end != 0).then_some(end)
    }
}

pub(super) fn inspect<R: Read + Seek>(
    file: &mut R,
    area: Range<u64>,
    track: &[u8],
    scale: Option<u64>,
    media: &mut Media,
) -> Option<()> {
    let number = uint(track, 0xd7).filter(|&n| n != 0)?;
    // Compressed or encrypted tracks require decoding first.
    if get(track, 0x6d80).is_some() {
        return None;
    }
    let length = area.end.checked_sub(area.start)?;
    // Old muxers sometimes explicitly store the identity TrackTimestampScale.
    let normal_clock = get(track, 0x23314f)
        .is_none_or(|data| data == 1.0f32.to_be_bytes() || data == 1.0f64.to_be_bytes());
    let timing = scale.is_some()
        && normal_clock
        && (media.video_bps == 0 || media.duration_ms == 0)
        && length <= MAX_AREA;
    let picture = media.depth == 0 && matches!(media.video.as_str(), "VP8" | "VP9");
    if !timing && !picture {
        return None;
    }
    let size = if timing {
        length
    } else {
        length.min(MAX_PREFIX)
    };
    file.seek(SeekFrom::Start(area.start)).ok()?;
    let mut data = vec![0; size as usize];
    file.read_exact(&mut data).ok()?;
    let mut scan = Scan {
        remaining: MAX_ELEMENTS,
        track: number,
        scale: scale.unwrap_or(1),
        bytes: 0,
        prior_cluster: None,
        frames: Vec::new(),
        media,
        picture_only: !timing,
    };
    scan.parse(&data, length)?;
    let ns = scan.span(track)?;
    if scan.media.video_bps == 0 {
        scan.media.video_bps = stats::rate(scan.bytes, ns).unwrap_or(0);
    }
    if scan.media.duration_ms == 0 {
        scan.media.duration_ms = millis(ns);
    }
    Some(())
}

pub(super) fn millis(ns: u64) -> u64 {
    ns / 1_000_000 + u64::from(ns % 1_000_000 >= 500_000)
}
