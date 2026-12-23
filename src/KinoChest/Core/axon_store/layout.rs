//! How KinoChest writes an AXON Next document for people to read.
use super::*;

/// One level of nesting in the files written.
const INDENT: &str = "  ";

/// Format nested AXON values for serialization tests.
#[cfg(test)]
pub(crate) fn document_text<T: Serialize>(document: &T) -> Result<String, String> {
    let fail = |e: serde_axon::Error| format!("AXON serialization failed: {e}");
    let value = serde_axon::to_value(document).map_err(fail)?;
    let mut out = String::new();
    write_readable(&mut out, &value, 0).map_err(fail)?;
    out.push('\n');
    Ok(out)
}

/// Writes `value` at nesting `depth`: a map, list, tuple, or record (a node with a brace body)
/// with one member per line, everything else as `serde_axon` spells it.
#[cfg(test)]
fn write_readable(out: &mut String, value: &Value, depth: usize) -> serde_axon::Result<()> {
    match value {
        Value::Map(pairs) | Value::OrderedMap(pairs) if !pairs.is_empty() => {
            let ordered = matches!(value, Value::OrderedMap(_));
            let mut members: Vec<&(Value, Value)> = pairs.iter().collect();
            if !ordered {
                members.sort_by(|a, b| key_bytes(&a.0).cmp(key_bytes(&b.0)));
            }
            out.push(if ordered { '[' } else { '{' });
            for (key, member) in members {
                new_line(out, depth + 1);
                match key {
                    Value::String(name) if is_plain_name(name) => out.push_str(name),
                    _ => out.push_str(&serde_axon::writer::to_string(key)?),
                }
                out.push(':');
                write_member(out, member, depth + 1)?;
            }
            new_line(out, depth);
            out.push(if ordered { ']' } else { '}' });
        }
        Value::List(items) | Value::Tuple(items) if !items.is_empty() => {
            let list = matches!(value, Value::List(_));
            out.push(if list { '[' } else { '(' });
            for item in items {
                new_line(out, depth + 1);
                write_readable(out, item, depth + 1)?;
            }
            new_line(out, depth);
            out.push(if list { ']' } else { ')' });
        }
        Value::Node(node)
            if node.style == NodeStyle::Brace
                && is_plain_name(&node.name)
                && node.attributes.iter().all(|(name, _)| is_plain_name(name))
                && !(node.attributes.is_empty() && node.children.is_empty()) =>
        {
            out.push_str(&node.name);
            out.push('{');
            let mut attributes: Vec<&(String, Value)> = node.attributes.iter().collect();
            attributes.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            for (name, member) in attributes {
                new_line(out, depth + 1);
                out.push_str(name);
                out.push(':');
                write_member(out, member, depth + 1)?;
            }
            for child in &node.children {
                new_line(out, depth + 1);
                write_readable(out, child, depth + 1)?;
            }
            new_line(out, depth);
            out.push('}');
        }
        // Scalars, empty containers, and what these files never hold (sets, anchors and
        // references, other node bodies, names that need quotes): serde_axon's own spelling.
        _ => out.push_str(&serde_axon::writer::to_string(value)?),
    }
    Ok(())
}

/// A member after its `name:`. As serde_axon's formatter lays AXON out, an opening bracket is
/// set off by a space (`entries: {`) and anything else follows the colon directly
/// (`watched:true`, `record:Movie{`).
#[cfg(test)]
fn write_member(out: &mut String, value: &Value, depth: usize) -> serde_axon::Result<()> {
    if matches!(
        value,
        Value::Map(_) | Value::OrderedMap(_) | Value::List(_) | Value::Tuple(_)
    ) {
        out.push(' ');
    }
    write_readable(out, value, depth)
}

pub(crate) fn new_line(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str(INDENT);
    }
}

/// A map key's bytes, by which Canonical AXON orders a map (keys are always strings).
#[cfg(test)]
fn key_bytes(key: &Value) -> &[u8] {
    match key {
        Value::String(text) => text.as_bytes(),
        _ => &[],
    }
}

/// A name AXON reads bare: an ASCII identifier that is not `null`, `true`, or `false` (a subset
/// of AXON's bare names; anything else is written in serde_axon's quoted form).
#[cfg(test)]
fn is_plain_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
        && !matches!(name, "null" | "true" | "false")
}

/// The first line of `settings.axn2`, `keys.axn2` and the catalogue's library documents: the
/// AXON 2026 document header, as `serde_axon` 1.2.0 reads it.
pub(crate) const DOCUMENT_HEADER: &str = "axon{edition:\"2026\"}\n";

/// `value` as AXON spells it.
pub(crate) fn spelled(value: &Value) -> Result<String, String> {
    serde_axon::writer::to_string(value).map_err(|e| format!("AXON serialization failed: {e}"))
}

/// A comment at nesting `depth`, each of its `lines` on a line of its own.
pub(super) fn write_comment(out: &mut String, depth: usize, lines: &[&str]) {
    for line in lines {
        new_line(out, depth);
        out.push_str("# ");
        out.push_str(line);
    }
}

/// `name: value` lines at nesting `depth`, the values (spelt already) lined up a space after the
/// longest name's colon.
pub(crate) fn write_attributes(out: &mut String, depth: usize, attributes: &[(&str, String)]) {
    let widest = attributes.iter().map(|(name, _)| name.len()).max();
    for (name, value) in attributes {
        new_line(out, depth);
        out.push_str(name);
        out.push(':');
        let gap = widest.unwrap_or_default() - name.len() + 1;
        out.extend(std::iter::repeat_n(' ', gap));
        out.push_str(value);
    }
}

/// A node `name{…}` at nesting `depth` holding `attributes` (see [`write_attributes`]).
pub(crate) fn write_node(
    out: &mut String,
    depth: usize,
    name: &str,
    attributes: &[(&str, String)],
) {
    new_line(out, depth);
    out.push_str(name);
    out.push('{');
    write_attributes(out, depth + 1, attributes);
    new_line(out, depth);
    out.push('}');
}

/// The days from 1970-01-01 to the date `year`-`month`-`day` (negative before it), in the
/// proleptic Gregorian calendar (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date `days` after 1970-01-01, as (year, month, day) (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = shifted_month + if shifted_month < 10 { 3 } else { -9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    // The caller bounds rendered temporals to years 1970 through 9999.
    (year as i32, month as u8, day as u8)
}

/// `secs` after the Unix epoch as an AXON date-time in UTC (`^2026-11-24T23:10:40Z`).
pub(crate) fn utc_date_time(secs: u64) -> Value {
    use serde_axon::value::{Date, DateTime, Temporal, Time, Zone};
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX / 2);
    let (year, month, day) = civil_from_days(days);
    let of_day = secs % 86_400;
    Value::Temporal(Temporal::DateTime(DateTime {
        date: Date { year, month, day },
        time: Time {
            hour: (of_day / 3_600) as u8,
            minute: (of_day % 3_600 / 60) as u8,
            second: (of_day % 60) as u8,
            nanosecond: 0,
            fraction_digits: None,
            zone: Zone::Zulu,
        },
    }))
}

/// AXON 2026 temporals stop at year 9999. Numeric Unix seconds remain lossless beyond it.
pub(crate) fn stored_time(seconds: u64) -> Value {
    match seconds {
        0 => Value::Null,
        1..=253_402_300_799 => utc_date_time(seconds),
        _ => Value::Int(seconds.to_string()),
    }
}

/// The Unix seconds an AXON date or date-time stands for: a date-time at its offset (one with
/// none taken as UTC), a date at its start in UTC. `None` for a time with no date, and for a
/// moment before 1970.
pub(crate) fn unix_secs_of(temporal: &serde_axon::value::Temporal) -> Option<u64> {
    use serde_axon::value::{Temporal, Zone};
    let (date, of_day, offset_minutes) = match temporal {
        Temporal::Date(date) => (date, 0, 0),
        Temporal::DateTime(moment) => {
            let time = &moment.time;
            let of_day =
                i64::from(time.hour) * 3_600 + i64::from(time.minute) * 60 + i64::from(time.second);
            let offset = match &time.zone {
                Zone::Local | Zone::Zulu => 0,
                Zone::Offset(minutes)
                | Zone::Named {
                    offset: minutes, ..
                } => *minutes,
            };
            (&moment.date, of_day, offset)
        }
        Temporal::Time(_) => return None,
    };
    let secs = days_from_civil(date.year, date.month, date.day) * 86_400 + of_day
        - i64::from(offset_minutes) * 60;
    u64::try_from(secs).ok()
}
