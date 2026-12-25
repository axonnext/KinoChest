//! The web services' replies, read with `serde_axon`.
//!
//! OMDb, TMDB and TVDb send their replies as JSON. AXON takes in JSON's names, strings,
//! numbers, `null`, `true` and `false`, commas, brackets and braces as they are, so a reply is read
//! by `serde_axon` straight into the app's own types, like every document the app reads; the app
//! has no JSON library. Only some of JSON's escapes are spelt otherwise, and those are respelt
//! first: `\u00e9` is `\u{e9}` in AXON (a pair of them for a character past U+FFFF is the one
//! character, `\u{1f3ac}`), `\/` is `/`, and `\b` and `\f` are `\u{8}` and `\u{c}`. A byte-order
//! mark before a reply is passed over.

use crate::Core::air_date::{last_day, leap_year};
use serde::de::DeserializeOwned;
use std::borrow::Cow;
use std::fmt::Write;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
const MAX_INLINE_WAIT: Duration = Duration::from_secs(5);

/// Credentials are only sent to the configured endpoint. A client setup failure is returned
/// to the caller, which cannot accidentally retry with reqwest's default redirect policy.
pub(crate) fn metadata_client(
    timeout: Duration,
    connect_timeout: Duration,
    direct: bool,
) -> Option<reqwest::blocking::Client> {
    let mut builder = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .timeout(timeout)
        .connect_timeout(connect_timeout);
    if direct {
        builder = builder.no_proxy();
    }
    builder.build().ok()
}

/// The failures of a service since its last answer, while it is asked about one title after
/// another. Three in a row mean that it cannot be reached now. That takes more than one title:
/// a service can also stumble over a single title every time, and the others must not wait for
/// that one.
#[derive(Debug, Default)]
pub(crate) struct Failures(Vec<String>);

impl Failures {
    const IN_A_ROW: usize = 3;

    /// The service answered.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// The service failed when asked about `title`. Returns whether to stop asking it.
    pub(crate) fn add(&mut self, title: &str) -> bool {
        self.0.push(title.to_owned());
        self.0.len() >= Self::IN_A_ROW && self.0.iter().any(|failed| failed != title)
    }

    /// Whether the service has failed three times in a row, each time about `title`.
    pub(crate) fn only_about(&self, title: &str) -> bool {
        self.0.len() >= Self::IN_A_ROW && self.0.iter().all(|failed| failed == title)
    }
}

/// The latest cooldown for this provider, shared by workers that use its production endpoint.
#[derive(Clone, Default)]
pub(crate) struct RateLimit(Arc<Mutex<Option<(Instant, Duration)>>>);

impl RateLimit {
    fn remaining(&self) -> Duration {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(Duration::ZERO, |(since, delay)| {
                delay.saturating_sub(since.elapsed())
            })
    }

    pub(crate) fn wait<E>(
        &self,
        sleep: impl Fn(Duration) -> Result<(), E>,
        deferred: impl Fn() -> E,
    ) -> Result<(), E> {
        loop {
            let remaining = self.remaining();
            if remaining.is_zero() {
                return Ok(());
            }
            if remaining > MAX_INLINE_WAIT {
                return Err(deferred());
            }
            sleep(remaining)?;
        }
    }

    fn record(&self, delay: Duration) {
        let mut cooldown = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if cooldown.is_none_or(|(since, old)| old.saturating_sub(since.elapsed()) < delay) {
            *cooldown = Some((Instant::now(), delay));
        }
    }
}

pub(crate) fn response_body(
    response: reqwest::blocking::Response,
    cooldown: &RateLimit,
) -> Result<(u16, String), String> {
    let status = response.status().as_u16();
    // None of the metadata clients asks for a range. A partial document
    // can still parse as a complete response, including a false empty list.
    if status == 206
        || (status == 200
            && response
                .headers()
                .contains_key(reqwest::header::CONTENT_RANGE))
    {
        return Err("the service supplied only part of the requested data".into());
    }
    if matches!(status, 429 | 503)
        && let Some(delay) = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|header| header.to_str().ok())
            .and_then(|header| retry_after(header, SystemTime::now()))
    {
        cooldown.record(delay);
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_METADATA_BYTES as u64)
    {
        return Err("metadata exceeds the response size limit".into());
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_METADATA_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "could not finish reading the response".to_string())?;
    if bytes.len() > MAX_METADATA_BYTES {
        return Err("metadata exceeds the response size limit".into());
    }
    String::from_utf8(bytes)
        .map(|text| (status, text))
        .map_err(|_| "the response was not valid UTF-8".to_string())
}

fn date_parts(day: &str, month: &str, year: &str) -> Option<(u32, u32, u32)> {
    if !(1..=2).contains(&day.len())
        || !day.bytes().all(|b| b.is_ascii_digit())
        || year.len() != 4
        || !year.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year = year
        .parse::<u32>()
        .ok()
        .filter(|y| (1..=9999).contains(y))?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? as u32 + 1;
    let last = last_day(year, month);
    let day = day.parse::<u32>().ok().filter(|d| (1..=last).contains(d))?;
    Some((year, month, day))
}

pub(crate) fn omdb_air_date(value: &str) -> Option<String> {
    let mut parts = value.split_ascii_whitespace();
    let (y, m, d) = date_parts(parts.next()?, parts.next()?, parts.next()?)?;
    parts
        .next()
        .is_none()
        .then(|| format!("{y:04}-{m:02}-{d:02}"))
}

fn http_seconds(year: u32, month: u32, day: u32, clock: &str) -> Option<u64> {
    let mut fields = clock.split(':');
    let mut next = || {
        let field = fields.next()?;
        if field.len() != 2 || !field.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        field.parse::<u64>().ok()
    };
    let (h, m, s) = (next()?, next()?, next()?);
    if fields.next().is_some() || h >= 24 || m >= 60 || s >= 60 {
        return None;
    }
    if year < 1970 {
        return Some(0);
    }
    let through = |y: u32| 365 * y + y / 4 - y / 100 + y / 400;
    let month_start = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap_day = u32::from(leap_year(year) && month > 2);
    let day_of_year = month_start[(month - 1) as usize] + leap_day + day - 1;
    let days = through(year - 1) - through(1969) + day_of_year;
    Some(u64::from(days) * 86_400 + h * 3600 + m * 60 + s)
}

/// Retry-After allows either decimal seconds or an HTTP date in any of the three HTTP formats.
fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    let now = now.duration_since(UNIX_EPOCH).ok()?;
    if value.len() > 64 {
        return None;
    }
    let fields: Vec<_> = value.split_ascii_whitespace().collect();
    let (date, clock) = match fields.as_slice() {
        [
            "Mon," | "Tue," | "Wed," | "Thu," | "Fri," | "Sat," | "Sun,",
            day,
            month,
            year,
            clock,
            "GMT",
        ] if day.len() == 2 => (date_parts(day, month, year)?, *clock),
        [
            "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun",
            month,
            day,
            clock,
            year,
        ] => (date_parts(day, month, year)?, *clock),
        [
            "Monday," | "Tuesday," | "Wednesday," | "Thursday," | "Friday," | "Saturday,"
            | "Sunday,",
            date,
            clock,
            "GMT",
        ] => {
            let mut parts = date.split('-');
            let (day, month, short) = (parts.next()?, parts.next()?, parts.next()?);
            if parts.next().is_some()
                || day.len() != 2
                || short.len() != 2
                || !short.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            // RFC 9110 interprets a two-digit year more than fifty years in the future
            // as the closest past year with those two final digits.
            let mut low = 1970u32;
            let mut high = 9999u32;
            while low < high {
                let middle = (low + high).div_ceil(2u32);
                if http_seconds(middle, 1, 1, "00:00:00")? <= now.as_secs() {
                    low = middle;
                } else {
                    high = middle - 1;
                }
            }
            let current_year = low;
            let latest = current_year + 50;
            let mut year = latest / 100 * 100 + short.parse::<u32>().ok()?;
            if year > latest {
                year -= 100;
            } else if year == latest {
                // Compare month, day and time too. Use a leap year to parse
                // the day until we know which century it belongs to.
                let (_, m, d) = date_parts(day, month, "2000")?;
                let anniversary = if (m, d) == (2, 29) && !leap_year(current_year) {
                    http_seconds(current_year, 3, 1, "00:00:00")?
                } else {
                    http_seconds(current_year, m, d, clock)?
                };
                if anniversary > now.as_secs() {
                    year -= 100;
                }
            }
            (date_parts(day, month, &year.to_string())?, *clock)
        }
        _ => return None,
    };
    let (year, month, day) = date;
    Some(Duration::from_secs(http_seconds(year, month, day, clock)?).saturating_sub(now))
}

/// Reads a reply into `T`. Why it could not be read gives the kind of fault and where it is, never
/// text from the reply, which can hold a token.
pub fn read<T: DeserializeOwned>(reply: &str) -> Result<T, String> {
    if reply.len() > MAX_METADATA_BYTES {
        return Err("metadata exceeds the response size limit".into());
    }
    serde_axon::from_str_with::<T>(&as_axon(reply), serde_axon::Options::default()).map_err(|e| {
        if e.line == 0 {
            e.category().as_str().to_string()
        } else {
            format!("{} at {}:{}", e.category().as_str(), e.line, e.column)
        }
    })
}

/// `reply` with its escapes spelt as AXON spells them (see the module's notes).
fn as_axon(reply: &str) -> Cow<'_, str> {
    let reply = reply.strip_prefix('\u{feff}').unwrap_or(reply);
    if !reply.contains('\\') {
        return Cow::Borrowed(reply);
    }
    // A backslash only ever starts an escape, so escapes are taken whole, in order: an escaped
    // backslash before a `u`, `/`, `b` or `f` stays as it is.
    let mut out = String::with_capacity(reply.len() + 16);
    let mut rest = reply;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let escape = &rest[at + 1..];
        let Some(kind) = escape.chars().next() else {
            out.push('\\');
            rest = "";
            break;
        };
        let mut taken = kind.len_utf8();
        match kind {
            '/' => out.push('/'),
            'b' => out.push_str("\\u{8}"),
            'f' => out.push_str("\\u{c}"),
            'u' if !escape[1..].starts_with('{') => match json_unicode(&escape[1..]) {
                Some((c, used)) => {
                    let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
                    taken += used;
                }
                // Not four hex digits: left for the parser to report.
                None => out.push_str("\\u"),
            },
            _ => {
                out.push('\\');
                out.push(kind);
            }
        }
        rest = &escape[taken..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// The character a JSON `\u` escape names, read from the four hex digits after its `\u` (and,
/// for the first half of a surrogate pair, the `\u` escape of the second half after them), with
/// how many bytes of `text` it took. A half of a pair on its own is U+FFFD, the replacement
/// character. `None` when `text` does not start with four hex digits.
fn json_unicode(text: &str) -> Option<(char, usize)> {
    let four = |s: &str| {
        s.get(..4)
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
    };
    let first = four(text)?;
    if (0xD800..0xDC00).contains(&first) {
        let second = text
            .get(4..)
            .and_then(|after| after.strip_prefix("\\u"))
            .and_then(four)
            .filter(|second| (0xDC00..0xE000).contains(second));
        return Some(match second {
            Some(second) => {
                let scalar = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
                (char::from_u32(scalar).unwrap_or('\u{FFFD}'), 10)
            }
            None => ('\u{FFFD}', 4),
        });
    }
    Some((char::from_u32(first).unwrap_or('\u{FFFD}'), 4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Hit {
        id: u64,
        title: String,
        #[serde(default)]
        poster_path: Option<String>,
        #[serde(default)]
        vote_average: f64,
        #[serde(default)]
        genre_ids: Vec<u32>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Page {
        page: u32,
        results: Vec<Hit>,
    }

    #[derive(Deserialize)]
    struct Text {
        a: String,
    }

    fn read_a(reply: &str) -> String {
        read::<Text>(reply).unwrap().a
    }

    #[test]
    fn a_service_is_given_up_only_when_different_titles_fail_in_a_row() {
        let mut failures = Failures::default();
        for _ in 0..5 {
            assert!(
                !failures.add("one"),
                "one title alone never stops the asking"
            );
        }
        assert!(failures.only_about("one") && !failures.only_about("two"));
        assert!(failures.add("two"), "a second title that fails settles it");
        failures.clear();
        assert!(!failures.only_about("one"));
        assert!(!failures.add("one") && !failures.add("two"));
        assert!(failures.add("one"));
    }

    #[test]
    fn metadata_limits_and_provider_dates() {
        assert!(read::<Text>(&" ".repeat(MAX_METADATA_BYTES + 1)).is_err());
        let now = UNIX_EPOCH + Duration::from_secs(784_111_770);
        for header in [
            "7",
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(retry_after(header, now), Some(Duration::from_secs(7)));
        }
        assert_eq!(retry_after("Sun, 31 Feb 1994 08:49:37 GMT", now), None);
        assert_eq!(omdb_air_date("29 Feb 2024").as_deref(), Some("2024-02-29"));
        assert_eq!(omdb_air_date("29 Feb 2023"), None);
    }

    #[test]
    fn a_two_digit_retry_date_observes_the_exact_fifty_year_limit() {
        let at = |y, m, d| Duration::from_secs(http_seconds(y, m, d, "03:04:05").unwrap());
        let now = at(2024, 1, 2);
        assert_eq!(
            retry_after("Tuesday, 02-Jan-74 03:04:05 GMT", UNIX_EPOCH + now),
            Some(at(2074, 1, 2) - now)
        );
        assert_eq!(
            retry_after("Wednesday, 02-Jan-74 03:04:06 GMT", UNIX_EPOCH + now),
            Some(Duration::ZERO)
        );
        let now = at(2050, 1, 2);
        assert_eq!(
            retry_after("Saturday, 02-Jan-00 03:04:05 GMT", UNIX_EPOCH + now),
            Some(at(2100, 1, 2) - now)
        );
        let leap = "Saturday, 29-Feb-76 03:04:05 GMT";
        assert_eq!(
            retry_after(leap, UNIX_EPOCH + at(2026, 2, 28)),
            Some(Duration::ZERO)
        );
        let march = at(2026, 3, 1);
        assert_eq!(
            retry_after(leap, UNIX_EPOCH + march),
            Some(at(2076, 2, 29) - march)
        );
    }

    #[test]
    fn malformed_provider_dates_are_ignored() {
        for header in [
            "invalid 02 Jan 2074 03:04:05 GMT",
            "Tue, +2 Jan 2074 03:04:05 GMT",
            "Tue, 02 Jan 2074 +3:04:05 GMT",
            "Tuesday, 02-Jan-+4 03:04:05 GMT",
            "Tue Jan 2 03:4:05 2074",
        ] {
            assert_eq!(retry_after(header, UNIX_EPOCH), None, "{header}");
        }
        assert_eq!(omdb_air_date("12 Feb +023"), None);
        assert_eq!(omdb_air_date("12 Feb 23"), None);
    }

    #[test]
    fn a_reply_is_read_into_the_apps_types() {
        // Laid out as TMDB sends it: commas, quoted names, `null`, floats and whole numbers,
        // names the app does not use, and line breaks within the reply.
        let reply = r#"{"page":1,"results":[
            {"adult":false,"backdrop_path":null,"genre_ids":[28,878],"id":603,
             "overview":"Set in the 22nd century, \"The Matrix\" tells the story\nof a hacker.",
             "popularity":51.207,"poster_path":"/f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg",
             "title":"The Matrix","vote_average":8.2},
            {"id":604,"title":"The Matrix Reloaded","poster_path":null,"vote_average":7}
        ],"total_pages":1,"total_results":2}"#;
        let page: Page = read(reply).unwrap();
        assert_eq!(page.page, 1);
        assert_eq!(
            page.results[0],
            Hit {
                id: 603,
                title: "The Matrix".into(),
                poster_path: Some("/f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg".into()),
                vote_average: 8.2,
                genre_ids: vec![28, 878],
            }
        );
        assert_eq!(page.results[1].poster_path, None);
        assert_eq!(
            page.results[1].vote_average, 7.0,
            "a whole number read as a float"
        );
    }

    #[test]
    fn unicode_escapes_are_read_as_the_characters_they_name() {
        // As TVDb sends `<`, `>` and `&`, and as other services send letters past ASCII.
        assert_eq!(
            read_a(r#"{"a":"\u003cb\u003e \u0026 caf\u00e9 CAF\u00C9"}"#),
            "<b> & café CAFÉ"
        );
        // A character past U+FFFF, as a pair, and a half of a pair alone.
        assert_eq!(read_a(r#"{"a":"\ud83c\udfac film"}"#), "🎬 film");
        assert_eq!(
            read_a(r#"{"a":"x\ud83cy \udfacz"}"#),
            "x\u{FFFD}y \u{FFFD}z"
        );
        // Control characters.
        assert_eq!(read_a(r#"{"a":"\u0001\u001f"}"#), "\u{1}\u{1f}");
        // Not four hex digits: an error, without quoting the reply.
        let why = read::<Text>(r#"{"a":"\u12"}"#).map(|t| t.a).unwrap_err();
        assert!(why.starts_with("invalid-escape"), "{why}");
    }

    #[test]
    fn the_other_escapes_json_spells_otherwise_are_read() {
        assert_eq!(read_a(r#"{"a":"AC\/DC"}"#), "AC/DC");
        assert_eq!(read_a(r#"{"a":"x\by\fz"}"#), "x\u{8}y\u{c}z");
        // An escaped backslash before `/`, `b`, `f` or `u` stays a backslash.
        assert_eq!(read_a(r#"{"a":"C:\\bin\\film"}"#), r"C:\bin\film");
        assert_eq!(read_a(r#"{"a":"\\/ \\u00e9"}"#), r"\/ \u00e9");
        // The escapes both spell alike read the same.
        assert_eq!(read_a(r#"{"a":"\"q\" \\ \t\r\n"}"#), "\"q\" \\ \t\r\n");
        // A reply that begins with a byte-order mark.
        assert_eq!(read_a("\u{feff}{\"a\":\"x\"}"), "x");
        // Nothing to respell: the reply is read as it came.
        assert!(matches!(as_axon(r#"{"a":"x"}"#), Cow::Borrowed(_)));
    }

    #[test]
    fn why_a_reply_could_not_be_read_never_quotes_it() {
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct Login {
            token: u64,
        }
        // A token where a number was expected, one in a reply cut short, and one left unquoted.
        for reply in [
            r#"{"token":"eyJ.secret-token.sig"}"#,
            r#"{"token":"eyJ.secret-token.sig"#,
            r#"{"token":eyJ.secret-token.sig}"#,
        ] {
            let why = read::<Login>(reply).unwrap_err();
            assert!(!why.contains("secret-token"), "{why}");
            assert!(!why.contains("eyJ"), "{why}");
        }
    }
}
