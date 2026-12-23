//! Measure a local fragmented movie from the selected track's sample runs.
//! Only commit a result after every fragment and its media extent are complete.
use super::{Reader, Span};
use std::collections::BTreeSet;
use std::io::{Cursor, Read, Seek};

// Keep random file reads to top-level boxes. Parse each moof in memory,
// within a shared budget, and skip the adjacent mdat without decoding it.
const MAX_ROOT_BOXES: usize = 32_768;
const MAX_FRAGMENT_BYTES: usize = 16 * 1024 * 1024;

fn word(data: &mut &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(data.split_off(..4)?.try_into().ok()?))
}

fn wide(data: &mut &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(data.split_off(..8)?.try_into().ok()?))
}

#[derive(Clone, Copy)]
struct Defaults {
    duration: u32,
    size: u32,
}

struct Tracks {
    ids: BTreeSet<u32>,
    selected: u32,
    samples: Defaults,
}

fn defaults<R: Read + Seek>(r: &mut Reader<R>, mut mvex: Span, id: u32) -> Option<Tracks> {
    let mut ids = BTreeSet::new();
    let mut track = None;
    while !mvex.is_empty() {
        let (tag, span) = r.next(&mut mvex)?;
        if &tag != b"trex" {
            continue;
        }
        let header = r.head::<24>(&span)?;
        let mut fields = &header[..];
        let version = word(&mut fields)?;
        let entry = word(&mut fields)?;
        if version != 0 || entry == 0 || !ids.insert(entry) {
            return None;
        }
        if entry != id {
            continue;
        }
        // Only the first sample description has been inspected.
        if word(&mut fields)? != 1 {
            return None;
        }
        track = Some(Defaults {
            duration: word(&mut fields)?,
            size: word(&mut fields)?,
        });
    }
    Some(Tracks {
        ids,
        selected: id,
        samples: track?,
    })
}

#[derive(Default)]
struct Totals {
    bytes: u64,
    ticks: u64,
    next_decode: Option<u64>,
}

impl Totals {
    fn add(&mut self, bytes: u64, ticks: u64) -> Option<()> {
        if bytes == 0 || ticks == 0 {
            return None;
        }
        self.bytes = self.bytes.checked_add(bytes)?;
        self.ticks = self.ticks.checked_add(ticks)?;
        self.next_decode = Some(self.next_decode.unwrap_or(0).checked_add(ticks)?);
        Some(())
    }
}

struct TrackHeader {
    base: u64,
    samples: Defaults,
}

fn track_header(
    mut fields: &[u8],
    mut samples: Defaults,
    moof: u64,
    first: bool,
) -> Option<TrackHeader> {
    let flags = word(&mut fields)?;
    word(&mut fields)?; // track ID already matched
    // Reject unknown versions, empty tracks and ambiguous inherited bases.
    if flags & !0x02003b != 0 {
        return None;
    }
    let base = if flags & 1 != 0 {
        wide(&mut fields)?
    } else if first || flags & 0x020000 != 0 {
        moof
    } else {
        return None;
    };
    if flags & 2 != 0 && word(&mut fields)? != 1 {
        return None;
    }
    if flags & 8 != 0 {
        samples.duration = word(&mut fields)?;
    }
    if flags & 16 != 0 {
        samples.size = word(&mut fields)?;
    }
    if flags & 32 != 0 {
        word(&mut fields)?;
    }
    fields.is_empty().then_some(TrackHeader { base, samples })
}

fn decode_time(mut fields: &[u8]) -> Option<u64> {
    let start = match word(&mut fields)? {
        0 => u64::from(word(&mut fields)?),
        0x01000000 => wide(&mut fields)?,
        _ => return None,
    };
    fields.is_empty().then_some(start)
}

// Each sample inherits trex defaults, overridden by tfhd and finally trun.
// Composition offsets rearrange presentation order, not elapsed decode time.
fn run(
    mut fields: &[u8],
    header: &TrackHeader,
    previous: Option<u64>,
    totals: &mut Totals,
) -> Option<Span> {
    let flags = word(&mut fields)?;
    if flags & !0x01000f05 != 0 || flags & 0x404 == 0x404 {
        return None;
    }
    let count = u64::from(word(&mut fields)?);
    let start = if flags & 1 != 0 {
        let offset = word(&mut fields)? as i32;
        header.base.checked_add_signed(i64::from(offset))?
    } else {
        previous.unwrap_or(header.base)
    };
    if flags & 4 != 0 {
        word(&mut fields)?;
    }
    let stride = u64::from((flags & 0xf00).count_ones()) * 4;
    if count * stride != fields.len() as u64 {
        return None;
    }
    let prior = totals.bytes;
    let Defaults { duration, size } = header.samples;
    if flags & 0x300 == 0 {
        // Constant sizes and durations need no loop over the declared count.
        totals.add(count * u64::from(size), count * u64::from(duration))?;
    } else {
        for mut sample in fields.chunks_exact(stride as usize) {
            let ticks = if flags & 0x100 != 0 {
                word(&mut sample)?
            } else {
                duration
            };
            let bytes = if flags & 0x200 != 0 {
                word(&mut sample)?
            } else {
                size
            };
            totals.add(u64::from(bytes), u64::from(ticks))?;
        }
    }
    let end = start.checked_add(totals.bytes - prior)?;
    (end > start).then_some(start..end)
}

fn fragment(data: &[u8], moof: u64, tracks: &Tracks, totals: &mut Totals) -> Option<Option<Span>> {
    let mut reader = Reader {
        file: &mut Cursor::new(data),
        boxes: data.len() / 8,
        config_bytes: 0,
    };
    let mut rest = 0..data.len() as u64;
    let mut extent: Option<Span> = None;
    let mut first = true;
    while !rest.is_empty() {
        let (tag, mut traf) = reader.next(&mut rest)?;
        if &tag != b"traf" {
            continue;
        }
        let (tag, h) = reader.next(&mut traf)?;
        if &tag != b"tfhd" {
            return None;
        }
        let fields = &data[h.start as usize..h.end as usize];
        let is_first = first;
        first = false;
        // An undeclared track may represent a damaged first or last video
        // fragment. Skipping it would silently shorten the measurement.
        let track = u32::from_be_bytes(fields.get(4..8)?.try_into().ok()?);
        if !tracks.ids.contains(&track) {
            return None;
        }
        if track != tracks.selected {
            continue;
        }
        let header = track_header(fields, tracks.samples, moof, is_first)?;
        let mut previous = None;
        let mut timed = false;
        while !traf.is_empty() {
            let (kind, span) = reader.next(&mut traf)?;
            let payload = &data[span.start as usize..span.end as usize];
            match &kind {
                b"tfhd" => return None,
                b"tfdt" => {
                    let stamp = decode_time(payload)?;
                    if timed
                        || previous.is_some()
                        || totals.next_decode.is_some_and(|next| next != stamp)
                    {
                        return None;
                    }
                    totals.next_decode = Some(stamp);
                    timed = true;
                }
                b"trun" => {
                    let range = run(payload, &header, previous, totals)?;
                    previous = Some(range.end);
                    if let Some(ref mut current) = extent {
                        if range.start < current.end {
                            return None;
                        }
                        current.end = range.end;
                    } else {
                        extent = Some(range);
                    }
                }
                _ => {}
            }
        }
        previous?;
    }
    // An audio-only fragment legitimately has no selected video range.
    if first {
        return None;
    }
    Some(extent)
}

pub(super) fn measure<R: Read + Seek>(
    r: &mut Reader<R>,
    mvex: Span,
    mut rest: Span,
    id: u32,
    mut prior_data: u64,
    initial: u64,
    ticks: u64,
) -> Option<(u64, u64)> {
    let tracks = defaults(r, mvex, id)?;
    let mut totals = Totals::default();
    if initial != 0 {
        totals.add(initial, ticks)?;
    }
    let mut tail = Reader {
        file: &mut *r.file,
        boxes: MAX_ROOT_BOXES,
        config_bytes: MAX_FRAGMENT_BYTES,
    };
    let mut in_fragments = false;
    let mut pending = None;
    while !rest.is_empty() {
        let start = rest.start;
        let (kind, data) = tail.next(&mut rest)?;
        match &kind {
            b"moof" => {
                if pending.is_some() || prior_data < initial {
                    return None;
                }
                in_fragments = true;
                pending = fragment(&tail.config(data)?, start, &tracks, &mut totals)?;
            }
            b"mdat" => {
                if !in_fragments {
                    prior_data += data.end - data.start;
                }
                if let Some(range) = pending.take()
                    && (range.start < data.start || range.end > data.end)
                {
                    return None;
                }
            }
            b"moov" => return None,
            _ => {}
        }
    }
    if pending.is_some() || prior_data < initial || totals.bytes == 0 {
        return None;
    }
    Some((totals.bytes, totals.ticks))
}
