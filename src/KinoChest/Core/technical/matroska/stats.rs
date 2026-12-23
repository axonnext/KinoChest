//! Read statistics for a single video TrackUID. Never pair byte counts
//! and durations across targets, separate Tag elements or languages.
use super::{children, get, uint, unpad};

#[derive(Default)]
pub(super) struct Stats {
    pub(super) explicit: Option<u64>,
    derived: Option<u64>,
    pub(super) duration: Option<u64>,
}

impl Stats {
    pub(super) fn bitrate(&self) -> Option<u64> {
        self.explicit.or(self.derived)
    }

    pub(super) fn merge(&mut self, other: Self) {
        self.explicit = self.explicit.or(other.explicit);
        if self.derived.is_none() && other.derived.is_some() {
            self.derived = other.derived;
            self.duration = other.duration;
        } else {
            self.duration = self.duration.or(other.duration);
        }
    }
}

pub(super) fn rate(bytes: u64, ns: u64) -> Option<u64> {
    let bps = (u128::from(bytes) * 8_000_000_000).checked_div(u128::from(ns))?;
    u64::try_from(bps).ok().filter(|n| *n != 0)
}

fn digits(s: &[u8]) -> Option<u64> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}

// Matroska statistics use hours:minutes:seconds with up to nine
// fractional digits. Hours may exceed a day.
fn duration(value: &[u8]) -> Option<u64> {
    let mut parts = value.split(|&b| b == b':');
    let hours = parts.next()?;
    let minutes = parts.next()?;
    let mut last = parts.next()?.split(|&b| b == b'.');
    let seconds = last.next()?;
    if hours.len() < 2 || minutes.len() != 2 || seconds.len() != 2 || parts.next().is_some() {
        return None;
    }
    let h = digits(hours)?;
    let m = digits(minutes)?;
    let s = digits(seconds)?;
    if m >= 60 || s >= 60 {
        return None;
    }
    let nanos = if let Some(frac) = last.next() {
        if frac.len() > 9 || last.next().is_some() {
            return None;
        }
        digits(frac)? * 10u64.pow(9 - frac.len() as u32)
    } else {
        0
    };
    let whole = h.checked_mul(3600)?.checked_add(m * 60 + s)?;
    whole
        .checked_mul(1_000_000_000)?
        .checked_add(nanos)
        .filter(|n| *n != 0)
}

#[derive(Default)]
struct Pair<'a> {
    language: Option<&'a [u8]>,
    bytes: Option<u64>,
    duration: Option<u64>,
    conflict: bool,
}

fn read_tag(tag: &[u8], uid: u64) -> Option<Stats> {
    let mut targets = children(tag).filter(|(id, _)| *id == 0x63c0);
    let target = targets.next()?.1;
    if targets.next().is_some()
        || uint(target, 0x63c5) != Some(uid)
        || children(target).filter(|(id, _)| *id == 0x63c5).count() != 1
        || children(target).any(|(id, _)| matches!(id, 0x63c4 | 0x63c6 | 0x63c9))
    {
        return None;
    }
    let mut stats = Stats::default();
    let mut pairs = [Pair::default(), Pair::default()];
    for (_, simple) in children(tag).filter(|(id, _)| *id == 0x67c8) {
        let (Some(key), Some(value)) = (get(simple, 0x45a3), get(simple, 0x4487)) else {
            continue;
        };
        if key.len() > 64 || value.len() > 24 {
            continue;
        }
        let key = unpad(key);
        let (key, slot) = match key.split_at_checked(key.len().saturating_sub(4)) {
            Some((key, suffix)) if suffix.eq_ignore_ascii_case(b"-eng") => (key, 1),
            _ => (key, 0),
        };
        let value = unpad(value).trim_ascii();
        if key.eq_ignore_ascii_case(b"BPS") || (slot == 0 && key.eq_ignore_ascii_case(b"BITSPS")) {
            stats.explicit = stats.explicit.or_else(|| digits(value).filter(|n| *n > 0));
            continue;
        }
        let pair = &mut pairs[slot];
        let (field, number) = if key.eq_ignore_ascii_case(b"NUMBER_OF_BYTES") {
            (&mut pair.bytes, digits(value).filter(|n| *n != 0))
        } else if key.eq_ignore_ascii_case(b"DURATION") {
            (&mut pair.duration, duration(value))
        } else {
            continue;
        };
        if let Some(n) = number {
            // A SimpleTag may specify an IETF language code, which
            // supersedes its older three-letter language field.
            let language = unpad(
                get(simple, 0x447b)
                    .or_else(|| get(simple, 0x447a))
                    .unwrap_or(b"und"),
            );
            pair.conflict |= language.is_empty()
                || !language.is_ascii()
                || pair
                    .language
                    .replace(language)
                    .is_some_and(|old| !old.eq_ignore_ascii_case(language));
            pair.conflict |= field.replace(n).is_some_and(|previous| previous != n);
        }
    }
    for pair in pairs {
        if pair.conflict {
            continue;
        }
        let Some(ns) = pair.duration else { continue };
        stats.duration = stats.duration.or(Some(ns));
        if let Some(bps) = pair.bytes.and_then(|bytes| rate(bytes, ns)) {
            stats.derived = Some(bps);
            stats.duration = Some(ns);
            break;
        }
    }
    Some(stats)
}

pub(super) fn read(tags: &[u8], uid: u64) -> Stats {
    let mut stats = Stats::default();
    if uid != 0 {
        for (_, tag) in children(tags).filter(|(id, _)| *id == 0x7373) {
            if let Some(entry) = read_tag(tag, uid) {
                stats.merge(entry);
            }
        }
    }
    stats
}
