//! What a video's file or folder name says about it, read the way release names are written:
//! `The.Matrix.1999.1080p.BluRay.x264-GROUP`, `Show Name - S01E02 - Title [1080p]`,
//! `[Group] Show - 05 (1080p)`, `Movie Title (2010)`.
//!
//! The title is the start of the name, up to the first thing that release names put after a
//! title: its year, a season or episode, a date, or a tag (a resolution, a source, a codec, an
//! audio format, an edition, a language...), with the separators between its words made spaces.
//! What comes first in a name is always part of the title, so `1917.2019.1080p` is `1917` from
//! 2019, and `2001.A.Space.Odyssey.1968` is `2001 A Space Odyssey` from 1968; a year with another
//! year straight after it is part of the title too (`Blade.Runner.2049.2017`).

use crate::Core::{
    air_date::AirDate,
    parser::{VideoExtension, video_extension},
};
use regex::{Captures, Regex};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

/// What a name says: its title (possibly empty), and the year, season and episode it gives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseName {
    pub title: String,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub(crate) episode_title: Option<String>,
}

/// The file extensions taken off a name before it is read.
const EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "mpg", "mpeg", "m2ts", "mts", "ts", "webm", "flv",
    "vob", "ogv", "ogm", "divx", "xvid", "3gp", "rmvb", "rm", "asf", "iso", "srt", "sub", "idx",
    "ass", "nfo",
];

/// What may stand on either side of a word: anything but a letter or a digit.
const EDGE_BEFORE: &str = r"(?:^|[^\p{L}\p{N}])";
const EDGE_AFTER: &str = r"(?:[^\p{L}\p{N}]|$)";
/// The edge before a season or episode: not an apostrophe either (`Ocean's11` is no season 11).
const MARKER_BEFORE: &str = r"(?:^|[^\p{L}\p{N}'’])";

/// `pattern` as a word, its match named `word`, with an edge on both sides.
fn edged(pattern: &str, flags: &str) -> Regex {
    Regex::new(&format!(
        "{flags}{EDGE_BEFORE}(?P<word>{pattern}){EDGE_AFTER}"
    ))
    .expect("a valid pattern")
}

/// `pattern` as a season or episode word: [`edged`], with no apostrophe before it.
fn marker(pattern: &str) -> Regex {
    Regex::new(&format!(
        "(?i){MARKER_BEFORE}(?P<word>{pattern}){EDGE_AFTER}"
    ))
    .expect("a valid pattern")
}

/// `pattern` as the start of a word, its match named `word`: an edge before it only.
fn starting(pattern: &str, flags: &str) -> Regex {
    Regex::new(&format!("{flags}{EDGE_BEFORE}(?P<word>{pattern})")).expect("a valid pattern")
}

/// `pattern` as the start of a season and episode: [`starting`], with no apostrophe before it.
fn starting_marker(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){MARKER_BEFORE}(?P<word>{pattern})")).expect("a valid pattern")
}

/// Tags in any letter case.
static TAGS: LazyLock<Regex> = LazyLock::new(|| {
    edged(
        concat!(
            // Resolutions.
            r"(?:240|360|480|540|576|720|900|1080|1440|2160|4320)[pi]|[248]k|uhd|fhd|qhd",
            r"|(?:3840|2560|1920|1440|1280|1024|960|854|848|720|704|640)[ ._]?[x×][ ._]?\d{3,4}",
            // Sources and streaming services.
            r"|blu[ .-]?ray(?:[ .-]?rip)?|b[dr][ .-]?rip|bd[ .-]?remux|bdmv|bd(?:25|50|66|100)",
            r"|remux|web[ .-]?dl|web[ .-]?rip|web[ .-]?cap|hdtv(?:rip)?|pdtv|sdtv|dsr(?:ip)?",
            r"|dthrip|dvbrip|sat[ .-]?rip|tvrip|dvd[ .-]?rip|dvd[ .-]?scr|dvd[ .-]?r|dvd[59]|dvdmux",
            r"|hd[ .-]?dvd(?:rip)?|hd[ .-]?rip|hdcam|cam[ .-]?rip|hd[ .-]?ts|telesync|telecine",
            r"|ts[ .-]?rip|(?:br|bd|dvd)?[ .-]?screener|br[ .-]?scr|vhs[ .-]?rip|vod[ .-]?rip",
            r"|ppv[ .-]?rip|uhd[ .-]?rip|r5|amzn|dsnp|hmax|atvp|pcok|pmtp|hulu",
            // Codecs.
            r"|[xh][ .]?26[45]|hevc|avc|xvid|divx|av1|vp9|mpeg[ .-]?2|vc[ .-]?1",
            r"|(?:8|10|12)[ .-]?bits?|hi10p?",
            // Audio.
            r"|aac(?:[ .]?[1-7][ .][01])?|e?ac[ .-]?3(?:[ .]?[1-7][ .][01])?",
            r"|ddp?(?:[ .]?[1-7][ .][01])|dd\+|truehd|atmos|flac|opus|mp3|l?pcm",
            r"|dts(?:[ .-]?(?:hd|x|es))?(?:[ .-]?ma)?(?:[ .]?[1-7][ .][01])?",
            // Picture.
            r"|hdr10(?:\+|plus)?|dovi|dolby[ .-]?vision",
            r"|(?:3d[ .-]+)?(?:h|half|full)?[ .-]?(?:sbs|ou|tab)|colou?ri[sz]ed|b&w",
            // Discs of a film split across several, a file's size, and a running time.
            r"|cd[ .-]?\d|dis[ck][ .-]?\d|\d+(?:[.,]\d+)? ?(?:mb|gb|mib|gib)",
            r"|\d{1,2}h ?\d{1,2} ?min|\d{2,3} ?min\.?",
            // Collections.
            r"|trilogy|quadrilogy|quadrology|tetralogy|pentalogy|hexalogy|heptalogy|octalogy",
            r"|duology|(?:all[ .-])?(?:movies?|films?)[ .-]collection",
            r"|(?:ultimate|complete)[ .-]collection|all[ .-](?:seasons|episodes|movies)",
            r"|full[ .-]series|mini[ .-]?series|(?:complete|full)[ .-]batch",
            // Subtitles and soundtracks.
            r"|multi[ .-]?subs?|dual[ .-]audio|(?:eng(?:lish)?[ .-])?(?:dubbed|subbed)",
            r"|eng(?:lish)?[ .-](?:dubs?|subs?)",
        ),
        "(?i)",
    )
});

/// Editions, which can also be words of a title (`The Uncut Story of...`, `Voyage of Time: The
/// IMAX Experience`), so they are tags only where tags or the end follow them (see
/// [`edition_stands`]).
static EDITIONS: LazyLock<Regex> = LazyLock::new(|| {
    edged(
        concat!(
            r"unrated|uncensored|uncut|remaster(?:ed)?|retail|criterion|imax|encore",
            r"|directors?'?s?[ .-]cut|(?:extended|theatrical|ultimate|final)[ .-](?:cut|edition|version)",
            r"|(?:special|collectors?'?s?|anniversary|limited)[ .-]edition",
        ),
        "(?i)",
    )
});

/// An edition that is a film released again under its title and that word, whose release names
/// carry the year it came out again, not the film's: `Avengers.Endgame.Encore.2026` is the 2019
/// film, back in cinemas in 2026 as `Avengers Endgame: Encore`.
static RE_RELEASES: LazyLock<Regex> = LazyLock::new(|| edged(r"encore", "(?i)"));

/// A group of two to four capitals in brackets of its own after a title, as a release or the one
/// who made it is marked. Check the title data before treating a code as a tag.
static BRACKETED_CAPITALS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\[(](?P<caps>[A-Z]{2,4})[\])]").expect("valid"));

/// Whether `caps`, in brackets after a title, is a tag (see [`BRACKETED_CAPITALS`]).
fn capital_tag(caps: &str) -> bool {
    let country = crate::Core::regions::possible_suffix(caps);
    let roman = caps.chars().all(|c| matches!(c, 'I' | 'V' | 'X'));
    !country && !roman
}

/// Some origin codes double as video tags. Preserve a parenthesized code at
/// the end of a show name, before its year or episode. Square brackets still
/// mark release information, as do tags after the episode number.
fn show_suffix_position(tail: &str, kind: NameKind) -> bool {
    if kind == NameKind::Movie {
        return false;
    }
    let separator = |c: char| " ._-".contains(c);
    let mut tail = tail.trim_start_matches(separator);
    if let Some(year) = words(&YEAR, tail).next() {
        let at = word_range(&year);
        if matches!(&tail[..at.start], "" | "(" | "[") {
            tail = tail[at.end..]
                .trim_start_matches([')', ']'])
                .trim_start_matches(separator);
        }
    }
    (kind == NameKind::Folder && tail.is_empty()) || starts_with_marker(tail)
}

pub(crate) fn starts_with_marker(text: &str) -> bool {
    [&*SEASON_EPISODE, &*SEASON, &*EPISODE]
        .into_iter()
        .any(|pattern| {
            words(pattern, text)
                .next()
                .is_some_and(|m| word_range(&m).start == 0)
        })
}

/// A tag in brackets of its own, which outside them would be a word of a title: `(Colour)`,
/// `[Full]`, `(Batch)`, `(English Dub)`, `(HD)`, a checksum (`[012073FE]`), a resolution without
/// its `p` (`(720)`).
static BRACKETED_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)[\[(](?:batch|(?:complete|full)[ ._-]batch|full|(?:eng(?:lish)?[ ._-]?)?",
        r"(?:sub(?:bed|s)?|dub(?:bed)?)|soft[ ._-]?subs?|hard[ ._-]?subs?|colou?r|b&w|digital",
        r"|anime|hd|sd|bd|(?-i:CG)|recap|[0-9a-f]{8}|480|576|720|1080|2160)[\])]",
    ))
    .expect("valid")
});

/// Provider IDs can accompany a movie or series name and even precede an
/// episode code. A four-digit ID is never the production year.
pub(crate) static PROVIDER_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[{\[](?:imdb-tt[0-9]{7,}|(?:tmdb|tvdb)-[0-9]+)[}\]]").expect("valid")
});

/// Extras added to a collection after its title: `+ OVA`, `+ Specials`, `+ 3 Movies`, `+extras`.
static PLUS_EXTRAS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)[ ._]*\+[ ._]*(?:\d+[ ._]*)?(?:ovas?|oads?|specials?|movies?|films?|extras?)",
        r"(?:[^\p{L}\p{N}]|$)",
    ))
    .expect("valid")
});

/// Tags release names write in capitals, which in another case are words of a title.
static CAPITAL_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    edged(
        concat!(
            r"WEB|HDR|DV|CAM|TS|TC|SCR|DVD|HC|NF|EXTENDED|REAL[ .]PROPER|PROPER|REPACK|RERIP",
            r"|LIMITED|INTERNAL|iNTERNAL|READ[ .]?NFO|CONVERT|DUBBED|SUBBED|MULTI|MULTi|DUAL",
            r"|COMPLETE|DC|BD|HD",
        ),
        "",
    )
});

/// The language of a release, as a tag in capitals, after the name has had a lower-case letter
/// (an all-capitals name can have one in its title: `THE.FRENCH.CONNECTION`).
static LANGUAGES: LazyLock<Regex> = LazyLock::new(|| {
    edged(
        concat!(
            r"ENGLISH|FRENCH|GERMAN|ITALIAN|SPANISH|RUSSIAN|JAPANESE|KOREAN|CHINESE|HINDI",
            r"|PORTUGUESE|DANISH|SWEDISH|NORWEGIAN|FINNISH|POLISH|DUTCH|CZECH|HUNGARIAN|TURKISH",
            r"|GREEK|HEBREW|ARABIC|THAI|VIETNAMESE|UKRAINIAN|SERBIAN|CROATIAN|ROMANIAN|BULGARIAN",
            r"|SLOVAK|SLOVENIAN|ESTONIAN|LATVIAN|LITHUANIAN|ICELANDIC|PERSIAN|INDONESIAN|MALAY",
            r"|FILIPINO|BENGALI|PUNJABI|URDU|TAMIL|TELUGU",
        ),
        "",
    )
});

/// A whole collection named after its title: `Complete Series`, `The Complete Season 3`,
/// `Complete (All Seasons)`, `Complete S01-S05`.
static COMPLETE: LazyLock<Regex> = LazyLock::new(|| {
    starting(
        concat!(
            r"(?:the[ .-])?complete[ ._-]*(?:[(\[]|series|seasons?|collection|set\b",
            r"|filmography|pack|box(?:set)?|edition|saga|trilogy|anthology|batch|s\d",
            r"|(?:movies?|films?)[ ._-]collection)",
        ),
        "(?i)",
    )
});

/// A date, as daily shows are named: `2019.05.12`, `12-05-2019`, `4th December 2020`.
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    edged(
        concat!(
            r"(?:19|20)\d\d(?:\.[01]\d\.[0-3]\d|-[01]\d-[0-3]\d|_[01]\d_[0-3]\d| [01]\d [0-3]\d)",
            r"|(?:19|20)\d\d[01]\d[0-3]\d",
            r"|[0-3]\d(?:\.[01]\d\.|-[01]\d-|_[01]\d_| [01]\d )(?:19|20)\d\d",
            // Month first, as in the United States: `10-30-2010`, `10-19-12`, `11/21/17`.
            r"|[01]\d(?:-[0-3]\d-|\.[0-3]\d\.|_[0-3]\d_| [0-3]\d )(?:19|20)\d\d|[01]\d-[0-3]\d-\d\d",
            r"|[01]?\d/[0-3]?\d/(?:19|20)?\d\d",
            r"|(?:[0-3]?\d(?:st|nd|rd|th)?[ ._-])?(?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?",
            r"|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?",
            r"|dec(?:ember)?)[ ._-](?:[0-3]?\d(?:st|nd|rd|th)?,?[ ._-])?(?:19|20)\d\d",
        ),
        "(?i)",
    )
});

/// The tag of a 3D picture's layout: `SBS`, `Half-OU`, `Full-SBS`.
static STEREO: LazyLock<Regex> =
    LazyLock::new(|| edged(r"(?:h|half|full)?[ .-]?(?:sbs|ou|tab)", "(?i)"));

static THREE_D: LazyLock<Regex> = LazyLock::new(|| edged(r"3d", "(?i)"));

/// A part or volume written against its number: `Part1` (but not `Part1ty`).
static GLUED_PART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(part|vol|volume|chapter)(\d+)\b").expect("valid"));

/// A number a file's name ends with, set off by a separator, with or without `Part` before it:
/// `StarWars.1`, `StarWars.Part1`, `Star Wars Part 1`, `Pines of the North 5`,
/// `Star.Wars.01`. Up to three digits, so never a year (`The.Matrix.1999` ends with none).
static SERIES_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[ ._-](?:part[ ._-]?)?(?P<n>\d{1,3})$").expect("valid"));

/// A year: 1870 to 2039 (`2049`, as in `Blade Runner 2049`, is no year).
static YEAR: LazyLock<Regex> = LazyLock::new(|| edged(r"18[7-9]\d|19\d\d|20[0-3]\d", ""));

/// A year and a round, as motor sport is named: `2021x21`.
static YEAR_ROUND: LazyLock<Regex> =
    LazyLock::new(|| edged(r"(?P<y>199\d|20[0-3]\d)x\d{1,3}", "(?i)"));

/// A season and an episode: `S01E02` (and `S01.E02`, `S01 E02`, `S01 E 02`, `S-17 E-08`,
/// `S8.Ep4`, `S01xE02`, `S01E02E03`, `S01E02-03`, `S004E111`, `S43 E10986`, `S1940E24` for a
/// show numbered by year, `SO2E04` with a letter O for the zero, `S0102` but not `S2009`, a year,
/// `S02 03`), `1x02`, `Episode 1.22`, `Season 4.16`, `Series 2.01`, `Series 05EP01`,
/// `Series 1, 02`, and a letter straight after them (`S03E02Title`).
static SEASON_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    starting_marker(concat!(
        r"so?-?(?P<s>\d{1,4})[ ._,:-]*x?[ ._-]*e(?:p(?:isode)?)?[ ._-]*(?:#[ ._]*)?(?P<e>\d{1,5})",
        r"(?:[ ._-]*(?:e|-)\d{1,5})*",
        r"|s(?P<s3>0\d|1[0-8]|2[1-9]|[3-9]\d)(?P<e3>\d{2})\b",
        r"|(?P<s2>\d{1,2})x(?P<e2>\d{1,3})(?:x\d{1,3})*\b",
        r"|(?:episode|season|series)[ ._]*(?P<s4>\d{1,2})\.(?P<e4>\d{2,3})\b",
        r"|s(?P<s5>\d{1,2})[ ._]+(?P<e5>\d{2})\b",
        r"|(?:seasons?|series)[ ._-]*(?P<s6>\d{1,3})[ ._,:-]*(?:episode|ep|e)[ ._-]*(?:#[ ._]*)?(?P<e6>\d{1,5})\b",
        r"|(?:seasons?|series)[ ._]*(?P<s7>\d{1,2}),[ ._]*(?P<e7>0\d)\b",
    ))
});

/// A season and an episode as only a file is named (a folder named so holds several):
/// `NCIS Season 11 01.mp4`, `Attack on Titan Season 3 - 11.mkv`, `Food Wars S4 - 11.mkv`.
static FILE_SEASON_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    starting_marker(r"(?:season|s)[ ._]*(?P<s>\d{1,2})[ ._]+(?:-[ ._]+)?(?P<e>\d{2,3})\b")
});

/// A season alone: `S02`, `Sn4`, `S2009` for a show numbered by year, `Season 2`, `Season S02`,
/// `2nd Season`, `Series 2`, and `S-06`. Several (`Seasons 1-3`, `Seasons 01`, `S01-S03`,
/// `S01-03`, `S01 / S02`, `Season S01-S07`, `Season 1, 2, 3`, `Season 1 2 3`, `Seasons 1 thru 7`,
/// `Season 1:11`, `Seasons 1 + 2`) end the title but give no one season.
static SEASON: LazyLock<Regex> = LazyLock::new(|| {
    marker(concat!(
        r"(?P<word_form>seasons?|series)[ ._-]*s?(?P<s>\d{1,2})",
        r"(?P<more>[ ._]*(?:-+|to|thru|through|\+|,|&|and|:|/)[ ._]*s?\d{1,2}",
        r"|(?:[ ._]+[1-9]\d?\b)+)?",
        r"|(?P<s3>\d{1,2}) ?(?:st|nd|rd|th)[ ._-]*season",
        r"|s(?P<dash>-)?(?P<s2>\d{1,2})",
        r"(?P<more2>[ ._]*-+[ ._]*s\d{1,2}|-\d{1,2}|(?:[ ._]*/[ ._]*s\d{1,2})+)?",
        r"|sn(?P<s4>\d{1,2})|s(?P<s5>(?:19|20)\d\d)",
    ))
});

/// A season and an episode a name starts with, with or without a following title.
static LEADING_SEASON_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?P<s>\d{1,2})\.(?P<e>\d{2})(?:(?:[ ._]+[-–—])?[ ._]+|$)").expect("valid")
});

/// The matching season confirms "02.05.The.River (1984)" even when a
/// year or a provider ID would make it ambiguous outside a season folder.
/// The caller strips leading air dates first. Keep the tail of the
/// matched label so a later hyphen in the title cannot cut it in two.
pub(crate) fn dotted_episode_in_season(stem: &str, season: u32) -> Option<(u32, &str)> {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?P<s>\d{1,2})\.(?P<e>\d{2})(?:[ ._–—-]|$)").expect("valid")
    });
    let found = LABEL.captures(stem)?;
    if number(&found, &["s"])? != season {
        return None;
    }
    let tail = &stem[found.name("e")?.end()..];
    if tail
        .trim_start_matches([' ', '.', '_'])
        .starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    Some((number(&found, &["e"])?, tail))
}

/// Check the initial dotted pair against the release reader's result so that
/// a leading date or an episode title containing digits cannot override it.
pub(crate) fn starts_with_dotted_episode(stem: &str, parsed: &ReleaseName) -> bool {
    LEADING_SEASON_EPISODE.captures(stem).is_some_and(|found| {
        parsed.season.is_some()
            && parsed.episode.is_some()
            && number(&found, &["s"]) == parsed.season
            && number(&found, &["e"]) == parsed.episode
    })
}

/// An episode alone: `E05`, `Ep 5`, `Ep #36`, `Ep02v2`, `Episode 5`, `Ep 1900`, and `3 of 11`
/// (the third). Several (`Episodes 1123-1133`, `Ep 1100-1110`, `E10 - E17`) end the title but
/// give no one episode.
static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    marker(concat!(
        r"(?:episodes?|eps?)[ ._-]*(?P<from>\d{1,4})[ ._]*-[ ._]*(?P<to>\d{1,4})",
        r"|e(?P<from2>\d{1,4})[ ._]*-[ ._]*e(?P<to2>\d{1,4})",
        r"|e(?P<e3>\d{1,3})|(?:ep|episode)[ ._-]*#?[ ._]*(?P<e>\d{1,4})(?:v\d)?",
        r"|(?P<e2>\d{1,2})[ ._-]?of[ ._-]?\d{1,2}",
    ))
});

/// An episode numbered after a dash, as anime is named: `Show - 05 [1080p]`, `Show - 05v2`,
/// `Show - 1001`, but not a year (`Show - 2019`); and a season and episode, `Show - 6.01 - Title`.
/// Several (`Show - 006-007`, `Show - 01 ~ 12`) end the title but give no one episode.
static DASHED_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"[ ._]-[ ._](?P<e>\d{1,4})(?:\.(?P<of>\d{2,3}))?(?P<more>-\d{1,4}|[ ._]*~[ ._]*\d{1,4})?",
        r"(?:v\d)?(?:[ ._\[(]|$)",
    ))
    .expect("valid")
});

/// What a name starts with that is not its title: a group or tag in brackets (`[Group] `,
/// `(SD) `, but not a number: `(500) Days of Summer`), and a site's name (`www.site.org - `).
static LEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:\s*\[[^\]]{1,80}\][ ._-]*|\s*\([^)]{0,40}[a-z][^)]{0,40}\)[ ._-]*",
        r"|\s*(?:www\.)?[a-z0-9-]+\.(?:com|org|net|to|tv|me|cc|io|info|xyz|ru|ws|in|co|nu|se|lol",
        r"|vip|club|site|top|biz)\s*[-–]+\s*)+",
    ))
    .expect("valid")
});

/// A year in brackets of its own: `[1995]`.
static LEADING_BRACKET_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(?P<y>18[7-9]\d|19\d\d|20[0-3]\d)\]").expect("valid"));

/// A year a name starts with, set off from the title: `(1974) - Stardust`, `1995 - Seven`.
static LEADING_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:\((?P<y>18[7-9]\d|(?:19|20)\d\d)\)[ ._-]*|(?P<y2>18[7-9]\d|(?:19|20)\d\d)[ ._]+-[ ._]+)")
        .expect("valid")
});

/// An episode number a name starts with, set off from the title: `102 - The Invitation`,
/// `1125 - One Piece`.
static LEADING_EPISODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?P<e>\d{1,4})[ ._]+-[ ._]+").expect("valid"));

/// A date a name starts with, as daily shows are named: `2023-04-14 Show Name`, `20200116 Show`.
/// A date with a year of two digits is a title there (`11-11-11`).
static LEADING_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^\s*(?:(?:19|20)\d\d[-._ ][01]\d[-._ ][0-3]\d|[0-3]\d[-._ ][01]\d[-._ ](?:19|20)\d\d",
        r"|[01]\d[-._ ][0-3]\d[-._ ](?:19|20)\d\d|(?:19|20)\d\d[01]\d[0-3]\d)(?:[ ._–—-]+|$)",
    ))
    .expect("valid")
});

/// Use the same date boundary for the release title and a season folder's
/// episode hint. A day or month cannot supply the episode number.
pub(crate) fn after_air_date(stem: &str) -> &str {
    LEADING_DATE
        .find(stem)
        .map_or(stem, |date| &stem[date.end()..])
}

/// A day written year first, as a daily show's files are named: `2024.03.15`, `2024-03-15`,
/// `20240315`.
static AIR_DATE: LazyLock<Regex> = LazyLock::new(|| {
    edged(
        concat!(
            r"(?:19|20)\d\d(?:\.[01]\d\.[0-3]\d|-[01]\d-[0-3]\d|_[01]\d_[0-3]\d| [01]\d [0-3]\d",
            r"|(?P<run>[01]\d[0-3]\d))",
        ),
        "",
    )
});

/// The time of day that a camera or a recorder writes after the date: `14.30.22`, `at 14-30`.
static TIME_OF_DAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^[ T._-]*(?:at[ ._]+)?(?:[01]\d|2[0-3])[ ._:h-]?[0-5]\d(?:[ ._:m-]?[0-5]\d)?s?",
        r"(?:[^\p{L}\p{N}]|$)",
    ))
    .expect("valid")
});

/// A name with the day an episode aired in it.
pub(crate) struct DatedName<'t> {
    pub(crate) date: AirDate,
    pub(crate) before: &'t str,
    pub(crate) after: &'t str,
    /// Written with separators, and not as one number.
    pub(crate) spelt_out: bool,
}

/// The day in a daily show's file name. `None` for a day in brackets, which only remarks on a
/// title, and for the time stamp of a recording.
pub(crate) fn dated_name(stem: &str) -> Option<DatedName<'_>> {
    let found = words(&AIR_DATE, stem).next()?;
    let at = word_range(&found);
    let digits: String = stem[at.clone()]
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let date = AirDate::from_number(digits.parse().ok()?)?;
    let (before, after) = (&stem[..at.start], &stem[at.end..]);
    (enclosed(stem, &at).is_none() && !TIME_OF_DAY.is_match(after)).then_some(DatedName {
        date,
        before,
        after,
        spelt_out: found.name("run").is_none(),
    })
}

/// What follows an episode's own code (`Show E05.mkv`), when that is where the reader found the
/// number.
pub(crate) fn after_episode_code<'t>(stem: &'t str, parsed: &ReleaseName) -> Option<&'t str> {
    let text = &stem[leading_end(stem)..];
    words(&EPISODE, text)
        .find(|found| found.name("e3").is_some() && number(found, &["e3"]) == parsed.episode)
        .map(|found| &text[word_range(&found).end..])
}

/// What follows an episode's number set off by a dash, as anime is named (`Show - 05 (1080p)`,
/// `Show - 05 - Title`), when that is where the reader found the number. Words right after a
/// number belong to it (`Studio - 101 Dogs`). A name that ends with its number can also be that
/// of a film in its series (see [`numbered_name`]), unless a release group stands before it or
/// the number has four digits. So can one with a single digit, which episodes write with a zero
/// in front: `Pines of the North - 1 - The First Snow`.
pub(crate) fn after_dashed_episode<'t>(stem: &'t str, parsed: &ReleaseName) -> Option<&'t str> {
    let text = &stem[leading_end(stem)..];
    let found = DASHED_EPISODE
        .captures_iter(text)
        .find(|found| !YEAR.is_match(&found["e"]))?;
    let digits = found.name("e")?;
    if found.name("of").is_some()
        || found.name("more").is_some()
        || number(&found, &["e"]) != parsed.episode
        || (digits.len() == 4 && digits.as_str() >= "1870")
    {
        return None;
    }
    let rest = &text[digits.end()..];
    let rest = match rest.as_bytes() {
        [b'v' | b'V', b'0'..=b'9', ..] => &rest[2..],
        _ => rest,
    };
    let next = rest.trim_start_matches([' ', '.', '_']);
    let revised = rest.len() < text.len() - digits.end();
    let an_episodes = revised || stem.trim_start().starts_with('[');
    let set_off = if digits.len() == 1 || next.is_empty() {
        an_episodes || digits.len() == 4
    } else {
        next.starts_with(['[', '(', '{', '-', '–', '—']) || starts_with_tag(next)
    };
    set_off.then_some(rest)
}

fn starts_with_tag(text: &str) -> bool {
    [&*TAGS, &*CAPITAL_TAGS, &*DATE, &*LANGUAGES, &*EDITIONS]
        .into_iter()
        .any(|tags| {
            words(tags, text)
                .next()
                .is_some_and(|tag| word_range(&tag).start == 0)
        })
}

/// The first number standing by itself in a name that `wanted` accepts, given what is before it,
/// and what is before and after it. A year, a date or a tag has none.
pub(crate) fn lone_number(
    text: &str,
    wanted: impl Fn(u32, &str) -> bool,
) -> Option<(u32, &str, &str)> {
    static LONE: LazyLock<Regex> = LazyLock::new(|| edged(r"\d{1,4}", ""));
    words(&LONE, text).find_map(|found| {
        let at = word_range(&found);
        let number = text[at.clone()].parse().ok()?;
        let before = &text[..at.start];
        (!YEAR.is_match(&text[at.clone()])
            && !in_date_or_tag(text, at.start)
            && wanted(number, before))
        .then(|| (number, before, &text[at.end..]))
    })
}

/// The season of a folder that has more than the season in its name.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FolderSeason {
    pub(crate) season: u32,
    /// The show, when the name gives it too, and its year: `Show (2011) Season 1`.
    pub(crate) show: Option<(String, Option<u32>)>,
}

/// Season folders as they are downloaded or labelled: `Season 1 (1080p)`, `Season 1 (2011)`,
/// `Season 1 - Subtitle`, `Show Season 1`, `Show.S01.1080p.WEB-DL`. Not the folder of a single
/// episode or of several seasons, nor of a season's extras or one of its discs, whose files are
/// numbered anew.
pub(crate) fn longer_season_folder(name: &str) -> Option<FolderSeason> {
    static ANOTHER_COUNT: LazyLock<Regex> = LazyLock::new(|| {
        edged(
            concat!(
                r"extras?|bonus|specials?|featurettes?|trailers?|teasers?|samples?|deleted",
                r"|interviews?|scenes|making|bloopers|outtakes|ovas?|oads?|subs|subtitles",
                r"|soundtracks?|ost|dis[ck]s?[ ._-]?\d*|cds?[ ._-]?\d*|dvd[ ._-]?\d{1,2}",
                r"|d\d{1,2}|vol(?:umes?)?[ ._-]?\d*",
            ),
            "(?i)",
        )
    });
    let name = name.trim();
    let named = read_folder(name);
    let season = named.season?;
    if named.episode.is_some() || explicit_season_episode(name).is_some() {
        return None;
    }
    let text = &name[leading_end(name)..];
    let found = words(&SEASON, text).find(|found| {
        found.name("more").is_none()
            && found.name("more2").is_none()
            && number(found, &["s", "s3", "s2", "s4", "s5"]) == Some(season)
    })?;
    let at = word_range(&found);
    let after = &text[at.end..];
    if ANOTHER_COUNT.is_match(after) {
        return None;
    }
    let title = named.title.trim();
    let labelled = ["", "Complete", "The Complete"]
        .iter()
        .any(|none| title.eq_ignore_ascii_case(none));
    if !labelled && !starts_with_marker(title) {
        let year = named.year.filter(|year| {
            words(&YEAR, &text[..at.start])
                .any(|found| text[word_range(&found)] == *year.to_string())
        });
        return Some(FolderSeason {
            season,
            show: Some((title.to_owned(), year)),
        });
    }
    // Without the show's name, words may follow only as a subtitle.
    let rest = after.trim_start_matches([' ', '.', '_']);
    (rest.is_empty()
        || rest.starts_with(['(', '[', '{', '-', '–', '—', ':'])
        || starts_with_tag(rest))
    .then_some(FolderSeason { season, show: None })
}

/// A bare number can belong to the show ("21 Jump Street E07"). Require
/// the episode code to agree with the release reader, which excludes tags.
pub(crate) fn has_episode_code(stem: &str, episode: Option<u32>) -> bool {
    episode.is_some()
        && words(&EPISODE, stem).any(|found| number(&found, &["e", "e3", "e2"]) == episode)
}

/// Each match of `regex` in `text`: words next to each other are all found (`1999.2000`), as the
/// edge after one is the edge before the next.
fn words<'t>(regex: &'t Regex, text: &'t str) -> impl Iterator<Item = Captures<'t>> + 't {
    let mut at = 0;
    std::iter::from_fn(move || {
        if at > text.len() {
            return None;
        }
        let found = regex.captures_at(text, at)?;
        let word = found.name("word").expect("every pattern has a word");
        at = if word.end() > at {
            word.end()
        } else {
            at + text[at..].chars().next().map_or(1, char::len_utf8)
        };
        Some(found)
    })
}

fn word_range(found: &Captures<'_>) -> Range<usize> {
    found
        .name("word")
        .expect("every pattern has a word")
        .range()
}

/// An apparent year after `Episode N` can be part of an air date or a resolution.
/// Use the same tag boundaries as the title reader when deciding whether this is a film.
pub(crate) fn in_date_or_tag(text: &str, at: usize) -> bool {
    [&*DATE, &*TAGS]
        .into_iter()
        .any(|regex| words(regex, text).any(|found| word_range(&found).contains(&at)))
        || PROVIDER_ID
            .find_iter(text)
            .any(|id| id.range().contains(&at))
}

fn number(found: &Captures<'_>, names: &[&str]) -> Option<u32> {
    names
        .iter()
        .find_map(|name| found.name(name))
        .and_then(|m| m.as_str().parse().ok())
}

/// `name` without a file extension it ends with.
fn without_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known)) =>
        {
            stem
        }
        _ => name,
    }
}

/// The names of the numbers [`SEASON_EPISODE`] and [`FILE_SEASON_EPISODE`] give for a season and
/// for an episode.
const SEASONS: &[&str] = &["s", "s3", "s2", "s4", "s5", "s6", "s7"];
const EPISODES: &[&str] = &["e", "e3", "e2", "e4", "e5", "e6", "e7"];

/// A single digit before an x-code can be a channel count (`2.0x3`, `5.1x6`)
/// or part of the show name (`Babylon.5.2x5`). Keep the usual audio decimals
/// and counts after release tags out of the season and episode numbers.
fn audio_track_count(text: &str, found: &Captures<'_>) -> bool {
    let Some(season) = found.name("s2") else {
        return false;
    };
    let prefix = &text[..season.start()];
    let mut back = prefix.chars().rev();
    back.next() == Some('.')
        && back.next().is_some_and(|c| c.is_ascii_digit())
        && !back.next().is_some_and(|c| c.is_ascii_digit())
        && (matches!(season.as_str(), "0" | "1") || TAGS.is_match(prefix))
}

/// A compact code or a written-out season and episode takes precedence over a
/// season folder. Use the same captures as the title reader, including the first
/// episode in a combined file. Bare numeric pairs remain folder-dependent.
pub(crate) fn explicit_season_episode(name: &str) -> Option<(u32, u32)> {
    let found = words(&SEASON_EPISODE, name)
        .find(|found| !audio_track_count(name, found))
        .or_else(|| words(&FILE_SEASON_EPISODE, file_stem(name)).next())?;
    Some((number(&found, SEASONS)?, number(&found, EPISODES)?))
}

/// Prevent a bare episode or season number from matching the same fragment
/// inside many unrelated TV filenames. This only classifies the whole input.
/// It never extracts a position or compares it with catalogue numbers.
pub(crate) fn number_only_query(query: &str) -> bool {
    static NUMBER_ONLY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^",
            r"(?:(?:so?|sn|seasons?|series|e|ep|episode)[\s._,:#-]*)?[0-9]+",
            r"(?:[\s._,:#~–—·+&/-]*(?:s|x|e|ep|episode|xe)?[\s._,:#-]*[0-9]+)*(?:v[0-9])?$",
        ))
        .expect("valid number-only TV filter")
    });
    let text =
        query.trim_matches(|c: char| c.is_whitespace() || "[](){}\"'‘’“”._-–—·:#".contains(c));
    // Only a number or a season/episode prefix can start a position.
    if !text.starts_with(|c: char| c.is_ascii_digit() || matches!(c, 's' | 'S' | 'e' | 'E'))
        || !text.as_bytes().iter().any(u8::is_ascii_digit)
    {
        return false;
    }
    if NUMBER_ONLY.is_match(text) {
        return true;
    }
    // Cover the scanner's less common forms, such as "3 of 11" and
    // "S2 x E05". A marker embedded in a title or filename is ordinary text.
    [&*SEASON_EPISODE, &*SEASON, &*EPISODE]
        .into_iter()
        .any(|pattern| {
            let Some(found) = pattern.captures(text) else {
                return false;
            };
            let marker = word_range(&found);
            if marker.start != 0 {
                return false;
            }
            let rest = text[marker.end..].trim_start_matches([' ', '.', '_', '-', '–', '—']);
            rest.is_empty()
                || EPISODE_CONTINUATION
                    .find(rest)
                    .is_some_and(|more| more.end() == rest.len())
        })
}

/// An exact title can consist of digits with punctuation, such as "9-1-1".
/// An episode label like "2x5" must never use that exception.
pub(crate) fn numeric_title_query(query: &str) -> bool {
    query.as_bytes().iter().any(u8::is_ascii_digit)
        && query
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_whitespace() || ".,_:-–—·~+/&".contains(c))
}

/// A complete filename such as "S02E05.mkv" can identify a real file. It
/// must not also pick every show whose filename happens to end that way.
/// Check this before number_only_query, since ".264" is a video extension.
pub(crate) fn numbered_filename_query(query: &str) -> bool {
    let path = Path::new(query.trim());
    !query.contains(['/', '\\'])
        && video_extension(path) != VideoExtension::No
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(number_only_query)
}

/// Some episode ranges continue outside the first code, as in
/// "Season 2 Episode 5 and 6" or "S2 E5 - E 6". Keep this check local to
/// the subtitle so words like "and" never become episode markers in a movie.
static EPISODE_CONTINUATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:(?:and|to|thru|through|of)[ ._-]+(?:e(?:p(?:isode)?)?[ ._-]*)?",
        r"|(?:e(?:p(?:isode)?)?|x)[ ._-]*)#?[ ._]*\d{1,5}\b",
    ))
    .expect("valid")
});

/// A code or a year can be enclosed in a pair of its own. A trailing
/// bracket alone, or a bracket around a larger group, is not a boundary.
fn enclosed(text: &str, span: &Range<usize>) -> Option<Range<usize>> {
    let open = span.start.checked_sub(1)?;
    match (text.as_bytes().get(open)?, text.as_bytes().get(span.end)?) {
        (b'(', b')') | (b'[', b']') => Some(open..span.end + 1),
        _ => None,
    }
}

/// Only the words between a single episode code and the first release tag
/// can name the episode. A range still identifies its first episode, but
/// its shared title isn't reliable evidence for that particular episode.
fn explicit_episode_title(
    text: &str,
    code: &Captures<'_>,
    mut end: usize,
    providers: &[Range<usize>],
    series_year: Option<&Range<usize>>,
) -> Option<String> {
    // Use the same capture that supplies the episode number. This also
    // covers separated and written codes without reparsing their spelling.
    let episode = EPISODES.iter().find_map(|name| code.name(name))?;
    let range = word_range(code);
    let mut start = episode.end();
    if start == range.end {
        if let Some(pair) = enclosed(text, &range) {
            start = pair.end;
        }
        // Only step over the year selected for the show. Preserve a
        // subtitle's own year, as in "S2E5 (1995) - Summer (1984)".
        if let Some(pair) = series_year.and_then(|at| enclosed(text, at))
            && text.get(start..pair.start).is_some_and(only_separators)
        {
            start = pair.end;
        }
    }
    // A provider tag before the code ends the *show* title. Only tags
    // after the code can end the episode title. Skip tags that separate
    // the code from the title, as in "S02E05 {tvdb-123} - The River".
    for tag in providers {
        if tag.end <= start {
            continue;
        }
        if tag.start >= end {
            break;
        }
        if only_separators(text.get(start..tag.start)?) {
            start = tag.end;
        } else {
            end = tag.start;
            break;
        }
    }
    let tail = text.get(start..end)?;
    let candidate = tail.trim_start_matches([' ', '.', '_', '-', '–', '—']);
    // A spaced dash before a number also matches the range syntax. A
    // number followed by a word can start a title ("24 Hours"), unlike
    // a padded or separately delimited second episode ("06 - The Return").
    let numbered = candidate.split_once([' ', '.']).is_some_and(|(n, rest)| {
        (1..=4).contains(&n.len())
            && !n.starts_with('0')
            && n.bytes().all(|c| c.is_ascii_digit())
            && rest.starts_with(char::is_alphabetic)
            && !EPISODE_CONTINUATION.is_match(rest)
    });
    if tail.len() == candidate.len()
        || (episode.end() != range.end && !(numbered && tail.starts_with(" - ")))
        || !(candidate.starts_with(char::is_alphabetic) || numbered)
        || EPISODE_CONTINUATION.is_match(candidate)
        || SEASON_EPISODE.is_match(candidate)
        || EPISODE.is_match(candidate)
        || DASHED_EPISODE.is_match(candidate)
    {
        return None;
    }
    let title = clean_title(candidate);
    // A lone release group, checksum or revision number isn't a title.
    title
        .split_whitespace()
        .any(|word| {
            word.contains(char::is_lowercase) && !word.contains(|c: char| c.is_ascii_digit())
        })
        .then_some(title)
}

/// Whether `text` is only separators: spaces, dots, underscores and dashes.
fn only_separators(text: &str) -> bool {
    text.chars().all(|c| " ._-–—".contains(c))
}

/// Whether `text` is only groups in brackets and separators: `[SP]`, `(HD) [BD]`.
fn only_brackets(text: &str) -> bool {
    let separator = |c: char| " ._-".contains(c);
    let mut rest = text.trim_start_matches(separator);
    while !rest.is_empty() {
        let close = match rest.chars().next() {
            Some('[') => ']',
            Some('(') => ')',
            _ => return false,
        };
        let Some(at) = rest.find(close) else {
            return false;
        };
        rest = rest[at + 1..].trim_start_matches(separator);
    }
    true
}

/// Whether what follows `at` in `text` is what follows a title: nothing, a bracket, a tag, a
/// year, or a season and episode.
fn tags_follow(text: &str, at: usize, tagged: &[Range<usize>]) -> bool {
    let rest = text[at..].trim_start_matches([' ', '.', '_', '-']);
    let next = text.len() - rest.len();
    let starts_rest =
        |found: Option<Captures<'_>>| found.is_some_and(|f| word_range(&f).start == 0);
    rest.is_empty()
        || rest.starts_with(['(', '[', '{', ')', ']', '}'])
        || tagged.iter().any(|tag| tag.start <= next && next < tag.end)
        || starts_rest(words(&YEAR, rest).next())
        || starts_rest(words(&SEASON_EPISODE, rest).next())
}

/// What a movie's file name says of its series, as someone numbering their files writes it at the
/// end of the name (see [`SERIES_NUMBER`]): the name before the number, in lower case with its
/// separators made single spaces (`StarWars.Part1.mkv` and `starwars 2.mkv` are both
/// `starwars`), and the number, its place in the series: `Pines of the North 4.mkv` is the
/// fourth, whatever year that movie came out. `None` for a name that ends otherwise.
pub fn numbered_name(file_name: &str) -> Option<(String, u32)> {
    let name = file_name.trim();
    let stem = match name.rsplit_once('.') {
        Some((stem, _))
            if !stem.is_empty() && video_extension(Path::new(name)) != VideoExtension::No =>
        {
            stem
        }
        _ => name,
    };
    let stem = stem.trim_end();
    let found = SERIES_NUMBER.captures(stem)?;
    let number = found["n"].parse().ok()?;
    let before = &stem[..found.get(0).expect("a match").start()];
    let words: Vec<&str> = before
        .split([' ', '.', '_', '-'])
        .filter(|word| !word.is_empty())
        .collect();
    (!words.is_empty()).then(|| (words.join(" ").to_lowercase(), number))
}

/// The place a movie's file name gives it in its series (see [`numbered_name`]): `StarWars.4.mkv`
/// and `StarWars.Part4.mkv` are fourth. `None` for a name that ends otherwise.
pub fn series_number(file_name: &str) -> Option<u32> {
    numbered_name(file_name).map(|(_, number)| number)
}

fn file_stem(name: &str) -> &str {
    let name = name.trim();
    let path = Path::new(name);
    if video_extension(path) != VideoExtension::No {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(name)
    } else {
        without_extension(name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NameKind {
    Folder,
    File,
    Movie,
}

/// Read a video file name with its recognised media suffix removed.
pub fn read_file(name: &str) -> ReleaseName {
    read_name(file_stem(name), NameKind::File)
}

/// Reuse the single-episode title rules when the season comes from a folder.
pub(crate) fn numbered_episode_title(season: u32, episode: u32, tail: &str) -> Option<String> {
    read_name(
        &format!("S{season:02}E{episode:02} - {tail}"),
        NameKind::File,
    )
    .episode_title
}

/// The path reader has ruled out an episode because the film's year follows
/// the number. Keep the episode wording in the title used for movie lookup.
pub(crate) fn movie_title(name: &str) -> String {
    read_name(file_stem(name), NameKind::Movie).title
}

/// Read a directory name without interpreting its final dotted word as a file extension.
pub fn read_folder(name: &str) -> ReleaseName {
    read_name(name.trim(), NameKind::Folder)
}

/// Read names of uncertain origin (including release filenames in the parser fixtures).
#[cfg(test)]
pub fn read(name: &str) -> ReleaseName {
    let trimmed = name.trim();
    if without_extension(trimmed).len() < trimmed.len() {
        read_file(trimmed)
    } else {
        read_folder(trimmed)
    }
}

/// Where a name's title begins: after the group or the site it starts with.
fn leading_end(name: &str) -> usize {
    LEADING
        .find(name)
        .map(|leading| leading.end())
        .filter(|&end| end < name.len())
        .unwrap_or(0)
}

fn read_name(name: &str, kind: NameKind) -> ReleaseName {
    let start = leading_end(name);
    let mut text = &name[start..];

    let mut year = None;
    let mut season = None;
    let mut episode = None;
    let before_the_rest =
        |found: &Captures<'_>| found.get(0).is_some_and(|whole| whole.end() < text.len());
    // An episode number a name starts with counts only in a name with no other year, season or
    // episode in it (`24 - S01E04` is the show `24`, and `300 - Rise of an Empire (2014)` a film).
    let nothing_else = |text: &str| {
        !words(&YEAR, text).any(|y| word_range(&y).start > 0)
            && words(&SEASON_EPISODE, text).next().is_none()
            && words(&SEASON, text).next().is_none()
            && words(&EPISODE, text).next().is_none()
    };
    if let Some(found) = LEADING_YEAR.captures(text).filter(before_the_rest)
        // A bare year before an episode code or a bracketed release year
        // can itself be the title ("1923 - S01E02", "1917 - (2019)").
        && found.name("y2").is_none_or(|_| {
            let rest = &text[found.get(0).expect("a match").end()..];
            !starts_with_marker(rest)
                && !(rest.starts_with('(') && LEADING_YEAR.is_match(rest))
                && !LEADING_BRACKET_YEAR.find(rest).is_some_and(|m| m.start() == 0)
        })
    {
        year = number(&found, &["y", "y2"]);
        text = &text[found.get(0).expect("a match").end()..];
    } else if let Some(found) = LEADING_DATE.captures(text).filter(before_the_rest) {
        // A daily show's date: its title is what follows.
        text = &text[found.get(0).expect("a match").end()..];
    } else if let Some(found) = LEADING_SEASON_EPISODE
        .captures(text)
        .filter(|found| kind == NameKind::File || before_the_rest(found))
        && nothing_else(text)
    {
        season = number(&found, &["s"]);
        episode = number(&found, &["e"]);
        text = &text[found.get(0).expect("a match").end()..];
    } else if let Some(found) = LEADING_EPISODE.captures(text).filter(before_the_rest)
        && nothing_else(text)
    {
        episode = number(&found, &["e"]);
        text = &text[found.get(0).expect("a match").end()..];
    }

    // Where the title ends: at the first thing a release name puts after it, never at the very
    // start (a name begins with its title).
    let mut end = text.len();
    let ends_at = |end: &mut usize, at: usize| {
        if at > 0 && at < *end {
            *end = at;
        }
    };

    // Tags, dates and collections, and where they are, so a year inside one (a date's, or a
    // resolution's `1920 x 808`) is not taken for the year.
    let mut tagged: Vec<Range<usize>> = Vec::new();
    for regex in [&*TAGS, &*CAPITAL_TAGS, &*DATE] {
        tagged.extend(words(regex, text).map(|found| word_range(&found)));
    }
    let collections: Vec<Range<usize>> = words(&COMPLETE, text)
        .map(|found| word_range(&found))
        .collect();
    tagged.extend(collections.iter().cloned());
    tagged.extend(BRACKETED_TAGS.find_iter(text).map(|found| found.range()));
    for found in BRACKETED_CAPITALS.captures_iter(text) {
        let caps = &found["caps"];
        let whole = found.get(0).expect("a match");
        if whole.as_str().starts_with('(')
            && whole.as_str().ends_with(')')
            && crate::Core::regions::possible_suffix(caps)
            && show_suffix_position(&text[whole.end()..], kind)
        {
            tagged.retain(|at| at.start < whole.start() || at.end > whole.end());
        } else if capital_tag(caps) {
            tagged.push(whole.range());
        }
    }
    tagged.extend(PLUS_EXTRAS.find_iter(text).map(|found| found.range()));
    let first_lower = text.find(char::is_lowercase);
    tagged.extend(
        words(&LANGUAGES, text)
            .map(|found| word_range(&found))
            .filter(|at| first_lower.is_some_and(|lower| lower < at.start)),
    );
    // `3D` is a tag in a release of a 3D picture (`Gravity.3D.2013.Half-SBS`), and a word of the
    // title otherwise (`Avatar.3D.2009`).
    if words(&STEREO, text).next().is_some() {
        tagged.extend(words(&THREE_D, text).map(|found| word_range(&found)));
    }
    // An edition is a tag where what follows it is what follows a title, the last first, so
    // editions in a row are all tags (`Uncut.Remastered.1080p`).
    let editions: Vec<Range<usize>> = words(&EDITIONS, text)
        .map(|found| word_range(&found))
        .collect();
    let mut re_release = false;
    for at in editions.into_iter().rev() {
        if tags_follow(text, at.end, &tagged) {
            re_release |= at.start > 0 && RE_RELEASES.is_match(&text[at.clone()]);
            tagged.push(at);
        }
    }
    for at in &tagged {
        if at.start > 0 {
            ends_at(&mut end, at.start);
        }
    }

    // Seasons and episodes, and where they are, so a number inside one (`Ep 1900`) is not taken
    // for the year.
    let mut marked: Vec<Range<usize>> = Vec::new();
    let episode_end = end;
    for id in PROVIDER_ID.find_iter(text) {
        ends_at(&mut end, id.start());
        marked.push(id.range());
    }
    // A season and episode (but not the end of a decimal number such as the audio's `2.0x3`), or
    // one as only a file is named.
    let season_episode = words(&SEASON_EPISODE, text)
        .find(|found| !audio_track_count(text, found))
        .or_else(|| {
            (kind == NameKind::File)
                .then(|| words(&FILE_SEASON_EPISODE, text).next())
                .flatten()
        });
    let providers = marked.len();
    let code_range = season_episode.as_ref().map(|found| {
        let code = word_range(found);
        enclosed(text, &code).unwrap_or(code)
    });
    if let Some(found) = &season_episode {
        let at = word_range(found);
        if at.start == 0 {
            // A name that starts with its season and episode gives no title: `S01E01.mkv`.
            end = 0;
        } else {
            ends_at(&mut end, at.start);
        }
        season = season.or_else(|| number(found, SEASONS));
        episode = episode.or_else(|| number(found, EPISODES));
        marked.push(at);
    }
    // The release's tags start here; an `S` or `E` and a number after them is one of them, as the
    // group's `S20` in `x264-S20` and `E411` in `x264-E411-CG` are. A collection is no such tag:
    // a season can follow it (`Complete S02`).
    let first_tag = tagged
        .iter()
        .filter(|at| !collections.contains(at))
        .map(|at| at.start)
        .filter(|&at| at > 0)
        .min();
    let before_tags = |at: &Range<usize>| first_tag.is_none_or(|tag| at.start < tag);
    // Keep ranges and release tags separate from individual season markers.
    // A dashed marker is credible only at a title boundary.
    let mut film_suffix = None;
    let mut several_seasons = false;
    let mut season_end = None;
    if let Some(found) = words(&SEASON, text).find(|found| {
        let at = word_range(found);
        let in_a_tag = tagged
            .iter()
            .filter(|tag| !collections.contains(tag))
            .any(|tag| tag.contains(&at.start));
        if in_a_tag {
            return false;
        }
        let written_out = found.name("word_form").is_some() || found.name("s3").is_some();
        let dashed = found.name("dash").is_some() && found.name("more2").is_none();
        let mut after = text[at.end..].chars();
        let half = written_out
            && after.next() == Some('.')
            && after.next().is_some_and(|c| c.is_ascii_digit())
            && !after.next().is_some_and(char::is_alphanumeric);
        !half
            && (!dashed || tags_follow(text, at.end, &tagged))
            && (written_out || before_tags(&at))
    }) {
        let at = word_range(&found);
        several_seasons = found.name("more").is_some() || found.name("more2").is_some();
        if kind == NameKind::File
            && at.start > 0
            && !several_seasons
            && found.name("word_form").is_some()
        {
            film_suffix = Some((at.end, end));
        }
        ends_at(&mut end, at.start);
        if !several_seasons {
            season = season.or_else(|| number(&found, &["s", "s3", "s2", "s4", "s5"]));
        }
        season_end = Some(at.end);
        marked.push(at);
    }
    // An episode, but not a part of a pack of several seasons (`[1 of 4]`).
    if kind != NameKind::Movie
        && let Some(found) = words(&EPISODE, text).next().filter(|found| {
            (found.name("e3").is_none() || before_tags(&word_range(found)))
                && !(several_seasons && found.name("e2").is_some())
        })
    {
        let at = word_range(&found);
        ends_at(&mut end, at.start);
        match (
            number(&found, &["from", "from2"]),
            number(&found, &["to", "to2"]),
        ) {
            // Several: `Episodes 1123-1133`.
            (Some(from), Some(to)) if to > from => {}
            // No range after all (`Episode 10 - 0.00.07`): the first number is the episode.
            (Some(from), _) => episode = episode.or(Some(from)),
            _ => episode = episode.or_else(|| number(&found, &["e3", "e", "e2"])),
        }
        marked.push(at);
    }
    // A number after a dash is an episode where the title would end there anyway, straight after
    // a season (`Kingdom 3rd Season - 02`), or after groups in brackets only (`Show (HD) - 05`); it
    // is never a year.
    if kind != NameKind::Movie
        && let Some(found) = DASHED_EPISODE
            .captures_iter(text)
            .find(|found| !YEAR.is_match(&found["e"]))
    {
        let dash = found.get(0).expect("a match").start();
        let after_season = season_end.is_some_and(|season_end| {
            season_end <= dash && only_separators(&text[season_end..dash])
        });
        let after_brackets = dash >= end && only_brackets(&text[end..dash]);
        if dash > 0 && (dash < end || after_season || after_brackets) {
            ends_at(&mut end, dash);
            if found.name("more").is_none() {
                match number(&found, &["of"]) {
                    // `Show - 6.01 - Title`: season 6, episode 1.
                    Some(of) if found["e"].len() <= 2 => {
                        season = season.or_else(|| number(&found, &["e"]));
                        episode = episode.or(Some(of));
                    }
                    _ => episode = episode.or_else(|| number(&found, &["e"])),
                }
            }
        }
    }

    // The year, never one in a tag, a date, a season or an episode: one in brackets when the name
    // has one (`Wonder Woman 1984 IMAX (2020)`), else the first after the start that has no other
    // year straight after it (but the same year twice is the year: `Silent House 2011 2011`), or
    // the first of a range (`1999-2001`).
    let in_a_tag = |at: &Range<usize>| {
        tagged
            .iter()
            .chain(&marked)
            .any(|tag| tag.start <= at.start && at.end <= tag.end)
    };
    if let Some(found) = words(&YEAR_ROUND, text)
        .find(|found| word_range(found).start > 0 && !in_a_tag(&word_range(found)))
    {
        ends_at(&mut end, word_range(&found).start);
        year = year.or_else(|| number(&found, &["y"]));
    }
    let years: Vec<Range<usize>> = words(&YEAR, text)
        .map(|found| word_range(&found))
        .filter(|at| at.start > 0 && !in_a_tag(at))
        .collect();
    // Prefer a series year before the episode code. A bracketed year can
    // also follow the code itself, but a year in a subtitle belongs to it.
    let years = if let Some(code) = code_range.as_ref().filter(|_| kind == NameKind::File) {
        let before = years.partition_point(|at| at.start < code.start);
        if before > 0 {
            &years[..before]
        } else if years.first().is_some_and(|at| {
            text.get(code.end..at.start)
                .and_then(|prefix| prefix.strip_suffix(['(', '[']))
                .is_some_and(only_separators)
        }) {
            &years[..]
        } else {
            &years[..0]
        }
    } else {
        &years[..]
    };
    let bracketed = years
        .iter()
        .find(|at| text[..at.start].ends_with(['(', '[']));
    let chosen = bracketed.or_else(|| {
        years.iter().enumerate().find_map(|(i, at)| {
            let next = years.get(i + 1);
            let between = next.map(|next| &text[at.end..next.start]);
            let is_range = between.is_some_and(|b| matches!(b.trim(), "-" | "–" | "~"));
            let is_followed = between.is_some_and(|b| b.chars().all(|c| " ._-()[]".contains(c)));
            let repeated = next.is_some_and(|next| text[at.clone()] == text[next.clone()]);
            (!is_followed || is_range || repeated).then_some(at)
        })
    });
    let episode_title = season_episode
        .as_ref()
        .filter(|_| kind == NameKind::File)
        .and_then(|code| {
            explicit_episode_title(
                text,
                code,
                episode_end,
                &marked[..providers],
                chosen.filter(|_| year.is_none()),
            )
        });
    if let Some(at) = chosen {
        // A standalone film can have "Season N" or "Series N" in its title.
        // Keep it when the release year follows directly. A folder, a range
        // or a file with an actual episode marker retains its TV meaning.
        if let Some((after_number, title_end)) = film_suffix
            && episode.is_none()
            && code_range.is_none()
            && after_number <= at.start
            && at.start <= title_end
            && text[after_number..at.start]
                .chars()
                .all(|c| c.is_whitespace() || matches!(c, '.' | '_' | '-' | '(' | '['))
        {
            season = None;
            end = title_end;
        }
        ends_at(&mut end, at.start);
        year = year.or_else(|| text[at.clone()].parse().ok());
    }
    // A year, or a season and episode, among the groups in brackets the name starts with:
    // `[Group] [1995] Title`, `[S8.Ep4] Title`.
    if year.is_none() {
        year = LEADING_BRACKET_YEAR
            .captures(&name[..start])
            .and_then(|found| number(&found, &["y"]));
    }
    if season.is_none()
        && episode.is_none()
        && let Some(found) = words(&SEASON_EPISODE, &name[..start]).next()
    {
        season = number(&found, SEASONS);
        episode = number(&found, EPISODES);
    }
    // A film released again names the year it came out again: it still ends the title, but it is
    // not the film's.
    if re_release {
        year = None;
    }

    ReleaseName {
        title: clean_title(&text[..end]),
        year,
        season,
        episode,
        episode_title,
    }
}

/// The title as written in a name: its separators made spaces (dots only when the name has no
/// spaces, so `Mr. Nobody` keeps its own), without the punctuation left at either end, a bracket
/// left open at the end, or groups in square brackets after it, out of the square brackets it is
/// in on its own, and with a number it starts with out of its brackets (`(500) Days of Summer`).
fn clean_title(raw: &str) -> String {
    let mut title = raw.replace('_', " ");
    if let Some(open) = title.rfind(['(', '[', '{'])
        && !title[open..].contains([')', ']', '}'])
    {
        title.truncate(open);
    }
    // A space before a year or episode code is not a space inside the title.
    if !title.trim_matches([' ', '-', '–', '—']).contains(' ') {
        title = title.replace('.', " ");
    }
    let ends = |c: char| c.is_whitespace() || "-–—:;,.+/|~*'\"".contains(c);
    let mut title = title.trim_matches(ends).to_string();
    // Groups in square brackets after the title name the release, not the video:
    // `Bleach 264 [012073FE]`, `Tokyo Drift [CR-Bt]`.
    while title.ends_with(']')
        && let Some(open) = title.rfind('[')
        && open > 0
    {
        title.truncate(open);
        title = title.trim_end_matches(ends).to_string();
    }
    // A title in square brackets of its own: `[Shrek The Third]`.
    if let Some(inner) = title
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        && !inner.contains(['[', ']'])
    {
        title = inner.trim().to_string();
    }
    // A number in brackets at the start: `(500) Days of Summer`.
    if let Some(rest) = title.strip_prefix('(')
        && let Some((number, after)) = rest.split_once(')')
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
    {
        title = format!("{number}{after}");
    }
    let title = title.replace("()", "").replace("[]", "").replace("{}", "");
    let title = GLUED_PART.replace_all(&title, "$1 $2");
    title
        .trim_matches(ends)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    type Seen = (String, Option<u32>, Option<u32>, Option<u32>);

    fn seen(name: &str) -> Seen {
        let read = read(name);
        (read.title, read.year, read.season, read.episode)
    }

    fn movie(title: &str, year: Option<u32>) -> Seen {
        (title.to_string(), year, None, None)
    }

    #[test]
    fn bare_positions_are_distinct_from_titles_and_filenames() {
        for input in [
            "5",
            "005",
            "S2E5",
            "[S02E05]",
            "( 2x5 )",
            "Season 2 Episode 5",
            "S2 E5",
            "02X05",
            "E05",
            "Episode 05",
            "ep. 5",
            "Series 2 EP 5",
            "S01E02E03",
            "S00E05",
            "S2",
            "#5",
        ] {
            assert!(number_only_query(input), "{input}");
        }
        for input in [
            "",
            "Room 5",
            "North Shore",
            "Café_02x05_Nord",
            "Signal.S02E05.wtv",
            "Signal.S02E05.HEVC",
            "S2E5.mkv",
            "5.mp4",
            "tt1234567",
            "2 Broke Girls",
            "24 (2001)",
        ] {
            assert!(!number_only_query(input), "{input}");
        }
        // Library search must not change how a scan reads filenames.
        for file in [
            "Signal.S02E05.mkv",
            "Signal.S2E5.mkv",
            "Signal.02x05.mkv",
            "Signal.2x5.mkv",
        ] {
            assert_eq!(explicit_season_episode(file), Some((2, 5)), "{file}");
        }
    }

    #[test]
    fn scanner_labels_and_ranges_are_never_filename_fragment_queries() {
        for label in [
            "Ep02v2",
            "3 of 11",
            "[S2 x E05]",
            "Season S02",
            "2nd Season",
            "Episodes 5-6",
            "S01E05-S01E06",
            "Season 2 Episode 5 and 6",
            "S02E05 – E06",
            "01 ~ 12",
        ] {
            assert!(number_only_query(label), "{label}");
            assert!(!number_only_query(&format!("Show.{label}.mkv")), "{label}");
            assert!(
                !number_only_query(&format!("{label} North Shore")),
                "{label}"
            );
        }
        for title in ["3 of a Kind", "3 of 11 Days", "24 (2001)", "S2 x E05.mkv"] {
            assert!(!number_only_query(title), "{title}");
        }
    }

    #[test]
    fn only_numeric_titles_can_use_the_exact_title_exception() {
        for title in ["24", "9-1-1", "19-2", "11.22.63", "19–2"] {
            assert!(number_only_query(title), "{title}");
            assert!(numeric_title_query(title), "{title}");
            assert!(!numbered_filename_query(title), "{title}");
        }
        for text in ["", "-", "S02E05", "2x5", "Episode 5", "3 of 11", "24.mkv"] {
            assert!(!numeric_title_query(text), "{text}");
        }
    }

    #[test]
    fn a_numbered_filename_needs_both_a_bare_marker_and_a_video_extension() {
        assert!(numbered_filename_query("S02E05.264"));
        assert!(numbered_filename_query("S02E05.x265"));
        for file in [
            "S02E05.mkv",
            "2x5.MP4",
            "Episode 5.wtv",
            "05.HEVC",
            "Ep02v2.avi",
        ] {
            assert!(numbered_filename_query(file), "{file}");
            assert!(!number_only_query(file), "{file}");
        }
        for text in [
            "North.mkv",
            "North.S02E05.mkv",
            "North.2x5.mp4",
            "S02E05",
            "S02E05.txt",
            "Season 2/S02E05.mkv",
            r"Season 2\S02E05.mkv",
        ] {
            assert!(!numbered_filename_query(text), "{text}");
        }
    }

    #[test]
    fn movies_are_read_up_to_their_year_or_first_tag() {
        for (name, title, year) in [
            (
                "The.Matrix.1999.1080p.BluRay.x264.mkv",
                "The Matrix",
                Some(1999),
            ),
            ("The Matrix (1999).mkv", "The Matrix", Some(1999)),
            ("The Matrix [1999] [1080p].mkv", "The Matrix", Some(1999)),
            ("Da Vinci Code DVDRip", "Da Vinci Code", None),
            (
                "Color.Of.Night.Unrated.DC.BRrip.x264",
                "Color Of Night",
                None,
            ),
            ("Mr. Nobody (2009)", "Mr. Nobody", Some(2009)),
            ("The.Grand.Budapest.Hotel", "The Grand Budapest Hotel", None),
            ("Inception.2010.1920x1080.mkv", "Inception", Some(2010)),
            ("Inception (2010) 1280x720.mkv", "Inception", Some(2010)),
            (
                "Arrival 2016 1920 x 808 x264 Phun Psyz",
                "Arrival",
                Some(2016),
            ),
            (
                "Masters.of.Menace.1990.DVDRip.x264-E411-CG.mkv",
                "Masters of Menace",
                Some(1990),
            ),
            (
                "The Visitor.1979.DVDRIP.x264.Brillo17(CG).mkv",
                "The Visitor",
                Some(1979),
            ),
            ("Spider-Man.2002.mkv", "Spider-Man", Some(2002)),
            ("Some.Movie.2016.WEB-DL.1080p.mkv", "Some Movie", Some(2016)),
            ("Some.Movie.WEB.1080p.mkv", "Some Movie", None),
            ("Web.of.Lies.2010.mkv", "Web of Lies", Some(2010)),
            ("Movie.Title.EXTENDED.1080p.mkv", "Movie Title", None),
            (
                "The.Extended.Family.2010.mkv",
                "The Extended Family",
                Some(2010),
            ),
            (
                "THE.FRENCH.CONNECTION.1971.mkv",
                "THE FRENCH CONNECTION",
                Some(1971),
            ),
            ("The.Movie.FRENCH.720p.mkv", "The Movie", None),
            (
                "www.Site.org - Movie.Title.2010.720p.mkv",
                "Movie Title",
                Some(2010),
            ),
            (
                "[Group] Movie Title (2010) [1080p].mkv",
                "Movie Title",
                Some(2010),
            ),
            ("Se7en.1995.mkv", "Se7en", Some(1995)),
            ("Apollo 13 (1995).mkv", "Apollo 13", Some(1995)),
            ("District 9 (2009).mkv", "District 9", Some(2009)),
            (
                "(500) Days of Summer (2009).mkv",
                "500 Days of Summer",
                Some(2009),
            ),
            (
                "300 - Rise of an Empire (2014).mkv",
                "300 - Rise of an Empire",
                Some(2014),
            ),
            ("Avatar.3D.2009.1080p.mkv", "Avatar 3D", Some(2009)),
            ("Robot 2.0 (2018).mkv", "Robot 2.0", Some(2018)),
            ("The Collection (2012)", "The Collection", Some(2012)),
            (
                "Ghost Busters *1984-2021* [720p]",
                "Ghost Busters",
                Some(1984),
            ),
            (
                "Birdman or (The Unexpected Virtue of Ignorance) (2014)",
                "Birdman or (The Unexpected Virtue of Ignorance)",
                Some(2014),
            ),
            ("The Red Inn BR-Screener 2007", "The Red Inn", Some(2007)),
            (
                "Bossi-Reality-REAL PROPER-CDM-FLAC-1999-MAHOU",
                "Bossi-Reality",
                Some(1999),
            ),
            ("'Lucky.Luke.1983.720p.mkv'", "Lucky Luke", Some(1983)),
            ("(1974) - Stardust", "Stardust", Some(1974)),
            ("1995 - Seven.avi", "Seven", Some(1995)),
        ] {
            assert_eq!(seen(name), movie(title, year), "{name}");
        }
    }

    #[test]
    fn a_year_at_the_start_or_before_another_year_is_the_titles() {
        for (name, title, year) in [
            ("1917.2019.1080p.BluRay.mkv", "1917", Some(2019)),
            ("1917 - (2019).1080p.mkv", "1917", Some(2019)),
            ("2012 - [2009] WEB-DL.mkv", "2012", Some(2009)),
            (
                "2009 - (500) Days of Summer.mkv",
                "500 Days of Summer",
                Some(2009),
            ),
            ("(2019) - 1917.mkv", "1917", Some(2019)),
            (
                "2001.A.Space.Odyssey.1968.mkv",
                "2001 A Space Odyssey",
                Some(1968),
            ),
            (
                "Blade.Runner.2049.2017.1080p.mkv",
                "Blade Runner 2049",
                Some(2017),
            ),
            (
                "Blade Runner 2049 (2017).mkv",
                "Blade Runner 2049",
                Some(2017),
            ),
            ("Blade.Runner.2049.1080p.mkv", "Blade Runner 2049", None),
            ("2012 (2009).mkv", "2012", Some(2009)),
            ("Movie 2012 (2009).mkv", "Movie 2012", Some(2009)),
            (
                "11-11-11.2011.1080p.BluRay.x264.DTS-FGT",
                "11-11-11",
                Some(2011),
            ),
        ] {
            assert_eq!(seen(name), movie(title, year), "{name}");
        }
        // A range gives its first year.
        assert_eq!(
            seen("Show Name (2010-2012)"),
            movie("Show Name", Some(2010))
        );
    }

    #[test]
    fn seasons_and_episodes_end_the_title() {
        for (name, title, season, episode) in [
            (
                "Breaking.Bad.S05E14.Ozymandias.1080p.mkv",
                "Breaking Bad",
                Some(5),
                Some(14),
            ),
            (
                "sons.of.anarchy.s05e10.480p.BluRay.x264-GAnGSteR",
                "sons of anarchy",
                Some(5),
                Some(10),
            ),
            ("Show.Name.S01.E02.720p.mkv", "Show Name", Some(1), Some(2)),
            ("Show Name S01E02E03.mkv", "Show Name", Some(1), Some(2)),
            ("24 - S01xE03.mp4", "24", Some(1), Some(3)),
            (
                "Desperate.Housewives.S0615.400p.WEB-DL.avi",
                "Desperate Housewives",
                Some(6),
                Some(15),
            ),
            (
                "Desperate_housewives_S03E02The Ballad.mkv",
                "Desperate housewives",
                Some(3),
                Some(2),
            ),
            (
                "Friends.2x05.The.One.With.Five.Steaks.mkv",
                "Friends",
                Some(2),
                Some(5),
            ),
            (
                "Archive 81 1X7 HDTV XviD.avi",
                "Archive 81",
                Some(1),
                Some(7),
            ),
            ("Show.Name.S02.1080p.BluRay.mkv", "Show Name", Some(2), None),
            ("Show Name Season 2 Complete", "Show Name", Some(2), None),
            (
                "Ace of the Diamond: 2nd Season",
                "Ace of the Diamond",
                Some(2),
                None,
            ),
            ("Show.Name.E05.720p.mkv", "Show Name", None, Some(5)),
            (
                "BBC Planet Earth [3 of 11] Caves.avi",
                "BBC Planet Earth",
                None,
                Some(3),
            ),
            (
                "[SubsPlease] Show Name - 05 (1080p) [ABCD1234].mkv",
                "Show Name",
                None,
                Some(5),
            ),
            ("Show Name - 01 - Pilot.mkv", "Show Name", None, Some(1)),
            (
                "Star Wars Episode 4 - A New Hope (1977).mkv",
                "Star Wars",
                None,
                Some(4),
            ),
            (
                "102 - The Invitation.avi",
                "The Invitation",
                None,
                Some(102),
            ),
            ("Show.Name.2019.05.12.720p.mkv", "Show Name", None, None),
            (
                "AEW DARK 4th December 2020 WEBRip h264-TJ",
                "AEW DARK",
                None,
                None,
            ),
        ] {
            let read = read(name);
            assert_eq!(
                (read.title.as_str(), read.season, read.episode),
                (title, season, episode),
                "{name}"
            );
        }
        assert_eq!(read("Doctor.Who.2005.S01E01.mkv").year, Some(2005));
        assert_eq!(read("Doctor.Who.2005.S01E01.mkv").title, "Doctor Who");
        assert_eq!(
            read("Star Wars Episode 4 - A New Hope (1977).mkv").year,
            Some(1977)
        );
        assert_eq!(
            read("Formula.1.2021x21.Saudi.Arabia.Race.1080p").year,
            Some(2021)
        );
        assert_eq!(
            read("Formula.1.2021x21.Saudi.Arabia.Race.1080p").title,
            "Formula 1"
        );
        // A resolution is no season and episode, and a date's year no year.
        for name in ["Old.Movie.1962.720x480.avi", "Inception.2010.1920x1080.mkv"] {
            assert_eq!(
                (read(name).season, read(name).episode),
                (None, None),
                "{name}"
            );
        }
        assert_eq!(read("Show.Name.2019.05.12.720p.mkv").year, None);
    }

    #[test]
    fn collections_end_the_title() {
        for (name, title) in [
            (
                "Breaking Bad Complete (All Seasons 1 to 5) -nelly-",
                "Breaking Bad",
            ),
            (
                "Friends.Complete.Series.S01-S10.720p.BluRay.x265",
                "Friends",
            ),
            (
                "Game of Thrones - The Complete Season 3 [HDTV]",
                "Game of Thrones",
            ),
            (
                "Avatar: The Last Airbender Full Series 720p",
                "Avatar: The Last Airbender",
            ),
            ("Dilbert complete series + en subs", "Dilbert"),
        ] {
            assert_eq!(read(name).title, title, "{name}");
        }
        // Words of a title stay.
        assert_eq!(read("The Complete Works 2010").title, "The Complete Works");
    }

    #[test]
    fn editions_are_tags_only_where_what_follows_a_title_follows_them() {
        for (name, title, year) in [
            ("Movie.Title.UNRATED.1080p.mkv", "Movie Title", None),
            ("Movie Title Uncut Remastered 1080p", "Movie Title", None),
            ("Movie Title Extended Edition.mkv", "Movie Title", None),
            ("Movie Title IMAX (2020).mkv", "Movie Title", Some(2020)),
            (
                "The.Uncut.Story.2010.1080p.mkv",
                "The Uncut Story",
                Some(2010),
            ),
            (
                "Space: The IMAX Experience (2016) 1080p",
                "Space: The IMAX Experience",
                Some(2016),
            ),
        ] {
            assert_eq!(seen(name), movie(title, year), "{name}");
        }
    }

    #[test]
    fn a_film_released_again_gives_its_title_not_the_years_it_came_back() {
        // Avengers: Endgame (2019), back in cinemas in 2026 as Avengers Endgame: Encore: the year
        // still ends the title, but it is the release's, so none is given.
        for name in [
            "Avengers.Endgame.Encore.2026.1080p.IMAX.DSNP.WEB-DL[Ben The Men].mp4",
            "Avengers.Endgame.Encore.2026.1080p.IMAX.DSNP.WEB-DL.DDP5.1.Atmos.H264.MP4-BTM",
            "Avengers Endgame Encore (2026).mkv",
        ] {
            assert_eq!(seen(name), movie("Avengers Endgame", None), "{name}");
        }
        // A film called Encore keeps its title and its year, and the word stays in a title where
        // no tag follows it.
        assert_eq!(seen("Encore.1951.DVDRip.avi"), movie("Encore", Some(1951)));
        assert_eq!(
            seen("The.Encore.Tour.2010.1080p.mkv"),
            movie("The Encore Tour", Some(2010))
        );
    }

    #[test]
    fn episodes_keep_region_codes_beyond_the_old_shortlist() {
        for suffix in ["FR", "BR", "JPN", "DE", "CG"] {
            let parsed = read(&format!("Series ({suffix}) S02E03.mkv"));
            assert_eq!(parsed.title, format!("Series ({suffix})"));
            assert_eq!(parsed.episode, Some(3));
        }
    }

    #[test]
    fn show_suffixes_can_overlap_video_tags() {
        let mut checked = 0;
        for (code, _) in crate::Core::regions::aliases() {
            let title = format!("Story ({code})");
            if !CAPITAL_TAGS.is_match(code) && !BRACKETED_TAGS.is_match(&title) {
                continue;
            }
            let file = read_file(&format!("{title} (2021) S02E03.mkv"));
            assert_eq!(file.title, title);
            assert_eq!(
                (file.year, file.season, file.episode),
                (Some(2021), Some(2), Some(3))
            );
            assert_eq!(read_folder(&title).title, title);
            assert_eq!(read_file(&format!("{title}.mkv")).title, "Story");
            assert_eq!(
                read_file(&format!("Story S02E03 ({code}).mkv")).title,
                "Story"
            );
            checked += 1;
        }
        assert!(checked > 0);
    }

    #[test]
    fn capitals_in_brackets_after_a_title_are_a_tag() {
        for (name, title, year) in [
            ("The Devil's Rain (CG).avi", "The Devil's Rain", None),
            (
                "The Devil's Rain (CG) (1975).avi",
                "The Devil's Rain",
                Some(1975),
            ),
            ("Movie Title [DC] 2010.mkv", "Movie Title", Some(2010)),
            // Not a country, which names a show's version, nor a Roman numeral.
            ("The Office (US).mkv", "The Office (US)", None),
            ("Rocky (II).avi", "Rocky (II)", None),
            // Nor capitals that are words of a title, outside brackets or in lower case.
            ("Mission CG 2012.mkv", "Mission CG", Some(2012)),
            ("Movie Title (Cg).mkv", "Movie Title (Cg)", None),
        ] {
            assert_eq!(seen(name), movie(title, year), "{name}");
        }
    }

    #[test]
    fn tags_in_brackets_and_groups_after_the_title_end_it() {
        for (name, title, year) in [
            (
                "Their First Mistake (Colour) DVDRip.avi",
                "Their First Mistake",
                None,
            ),
            ("Movie Title (HD).m4v", "Movie Title", None),
            ("Movie Title [BD] [1080p].mkv", "Movie Title", None),
            (
                "Movie Title (Complete Batch) [10bit 720p]",
                "Movie Title",
                None,
            ),
            ("Movie Title (720).mp4", "Movie Title", None),
            ("Movie Title [012073FE].avi", "Movie Title", None),
            (
                "Movie Title: Second Part [CR-Bt]",
                "Movie Title: Second Part",
                None,
            ),
            ("[Movie Title] [1080p] [BDRip]", "Movie Title", None),
            (
                "Silent House 2011 2011 480p BRRiP XViD",
                "Silent House",
                Some(2011),
            ),
            ("Movie 2024 1080p WEB-DL x264-S20.mkv", "Movie", Some(2024)),
            ("Movie Title Part1 720p.mkv", "Movie Title Part 1", None),
            ("Compilation Part1ty 720p", "Compilation Part1ty", None),
        ] {
            assert_eq!(seen(name), movie(title, year), "{name}");
        }
    }

    #[test]
    fn collections_and_their_extras_end_the_title() {
        for (name, title) in [
            (
                "Franchise - Complete Movie Collection (2002-2022) 1080p",
                "Franchise",
            ),
            ("Show Name + OVA (BD 1080p)", "Show Name"),
            ("Show Name+Specials [BD 1080p]", "Show Name"),
            ("Show Name 1-15+ 3 Movies", "Show Name 1-15"),
            (
                "Star Trek Original Series TOS +extras 720p",
                "Star Trek Original Series TOS",
            ),
            (
                "Show Name English Dub 001-112 BD (1280x720 AAC)",
                "Show Name",
            ),
            ("Band of Brothers Miniseries 1080p", "Band of Brothers"),
            ("Show Name (Complete Batch) [720p]", "Show Name"),
        ] {
            assert_eq!(read(name).title, title, "{name}");
        }
    }

    #[test]
    fn season_words_follow_file_context_independently_of_the_title() {
        for prefix in ["Doors Open", "Quiet Fields", "Leeward"] {
            for marker in ["Season", "Series"] {
                let stem = format!("{prefix} {marker} 3");
                let film = read_file(&format!("{stem} (2012).mkv"));
                assert_eq!(
                    (film.title.as_str(), film.season, film.year),
                    (stem.as_str(), None, Some(2012))
                );
                let folder = read_folder(&format!("{stem} (2012)"));
                assert_eq!((folder.title.as_str(), folder.season), (prefix, Some(3)));
                let episode = read_file(&format!("{stem} Episode 4 (2012).mkv"));
                assert_eq!(
                    (episode.title.as_str(), episode.season, episode.episode),
                    (prefix, Some(3), Some(4))
                );
            }
        }
    }

    #[test]
    fn seasons_and_episodes_in_more_spellings() {
        for (name, title, season, episode) in [
            (
                "Breaking Bad Season 2 (2009)",
                "Breaking Bad",
                Some(2),
                None,
            ),
            (
                "Empty Nest Season 1 (1988 - 89)",
                "Empty Nest",
                Some(1),
                None,
            ),
            (
                "Arrested Development SO2E04.avi",
                "Arrested Development",
                Some(2),
                Some(4),
            ),
            (
                "Sons of Anarchy Sn4 Ep14 HD-TV",
                "Sons of Anarchy",
                Some(4),
                Some(14),
            ),
            (
                "Steptoe And Son Series 05EP01 A Death In The Family.mp4",
                "Steptoe And Son",
                Some(5),
                Some(1),
            ),
            (
                "Stargate SG-1. Season 4.16. (2010).avi",
                "Stargate SG-1",
                Some(4),
                Some(16),
            ),
            (
                "Show Name Series 2.01 Title.mkv",
                "Show Name",
                Some(2),
                Some(1),
            ),
            (
                "My Family, Series 1, 02 Pain In The Class 720p.mkv",
                "My Family",
                Some(1),
                Some(2),
            ),
            (
                "Prehistoric Planet (2022) S-02 E 01.720p",
                "Prehistoric Planet",
                Some(2),
                Some(1),
            ),
            ("Peaky Blinders S-06", "Peaky Blinders", Some(6), None),
            ("Show Name S-3 DISC 5 dvdrip", "Show Name", Some(3), None),
            (
                "Show Name - 6.01 - Title.mkv",
                "Show Name",
                Some(6),
                Some(1),
            ),
            (
                "Kingdom 3rd Season - 02 [1080p].mkv",
                "Kingdom",
                Some(3),
                Some(2),
            ),
            ("Show Name S4 - 11 (1080p)", "Show Name", Some(4), Some(11)),
            (
                "[Group] Show Name - 1001 [720p].mkv",
                "Show Name",
                None,
                Some(1001),
            ),
            ("Show Name Ep 1900 VHSRip", "Show Name", None, Some(1900)),
            (
                "[Eng Sub] Show Name Ep #36 [8CF3ADFA].mkv",
                "Show Name",
                None,
                Some(36),
            ),
            (
                "Show_Name_Ep02v2_(41858470).mkv",
                "Show Name",
                None,
                Some(2),
            ),
            (
                "Show Name Episode 10 - 0.00.07.mp4",
                "Show Name",
                None,
                Some(10),
            ),
            ("Show Name (HD) - 05.mkv", "Show Name", None, Some(5)),
            ("[Group] Show [SP] - 01.mkv", "Show", None, Some(1)),
            (
                "[S8.Ep4] Show Name - Title.mp4",
                "Show Name - Title",
                Some(8),
                Some(4),
            ),
        ] {
            let read = read(name);
            assert_eq!(
                (read.title.as_str(), read.season, read.episode),
                (title, season, episode),
                "{name}"
            );
        }
        // The same words can be part of a movie title or a television folder.
        assert_eq!(
            seen("Open Season 2 (2008) 720p BrRip x264.mkv"),
            movie("Open Season 2", Some(2008))
        );
        assert_eq!(read_folder("Open Season 2").season, Some(2));
        assert_eq!(
            seen("Chevrolet S-10 Pickup Restoration 1080p"),
            movie("Chevrolet S-10 Pickup Restoration", None)
        );
        // An episode's number is no year.
        assert_eq!(read("Show Name Ep 1900 VHSRip").year, None);
    }

    #[test]
    fn several_seasons_or_episodes_give_no_one() {
        for (name, title) in [
            ("The Simpsons Season 20 21 22 23 24", "The Simpsons"),
            ("Show Name Seasons 1 thru 7 Complete, X264", "Show Name"),
            ("Show Name Season 1:11", "Show Name"),
            ("Show Name ALL Seasons - S01 / S02 / S03", "Show Name"),
            (
                "Show Name - Complete series all Seasons 52 episodes [DVDRip]",
                "Show Name",
            ),
            ("Skins Season S01-S07 COMPLETE UK Soundtrack 720p", "Skins"),
            ("Show Name Seasons 01-06 [1 of 4]", "Show Name"),
            ("Show Name Ep 1100-1110", "Show Name"),
            (
                "Show Name - Episodes 1123-1133 (English Dub) 720p",
                "Show Name",
            ),
            ("Show Name E10 - E17 [CW]", "Show Name"),
            ("Show Name - 006-007.mkv", "Show Name"),
            ("Show Name - 01 ~ 12 [720p]", "Show Name"),
            ("Show Name Season 3 - 11", "Show Name"),
        ] {
            let read = read(name);
            assert_eq!(
                (read.title.as_str(), read.season, read.episode),
                (title, None, None),
                "{name}"
            );
        }
    }

    #[test]
    fn a_file_is_one_episode_where_a_folder_can_hold_several() {
        let file = read("Show Name Season 3 - 11 (BD 1080p).mkv");
        assert_eq!(
            (file.title.as_str(), file.season, file.episode),
            ("Show Name", Some(3), Some(11))
        );
        let file = read("NCIS Season 11 01.mp4");
        assert_eq!(
            (file.title.as_str(), file.season, file.episode),
            ("NCIS", Some(11), Some(1))
        );
        let folder = read("Show Name Season 3 - 11");
        assert_eq!((folder.season, folder.episode), (None, None));
    }

    #[test]
    fn a_daily_shows_date_is_neither_its_title_nor_its_year() {
        for (name, title) in [
            ("The Ed Show 10-19-12.mp4", "The Ed Show"),
            ("Show_Name_20200116_19302000.mp4", "Show Name"),
            ("2023-04-14 Show Name #2.mkv", "Show Name #2"),
        ] {
            assert_eq!(seen(name), movie(title, None), "{name}");
        }
        // A date with a year of two digits a name starts with is its title.
        assert_eq!(
            seen("11-11-11.2011.1080p.mkv"),
            movie("11-11-11", Some(2011))
        );
    }

    #[test]
    fn month_first_air_dates_are_removed_on_either_side_of_the_title() {
        for name in [
            "10-30-2021 Morning Show.mkv",
            "10.30.2021.Morning.Show.mkv",
            "10_30_2021_Morning_Show.mkv",
            "Morning Show 10 30 2021.mkv",
            "Morning.Show.10.30.2021.mkv",
        ] {
            assert_eq!(seen(name), movie("Morning Show", None), "{name}");
        }
        assert_eq!(
            seen("11-11-11.2011.1080p.mkv"),
            movie("11-11-11", Some(2011))
        );
    }

    #[test]
    fn a_name_that_is_all_title_is_read_whole() {
        assert_eq!(seen("Breaking Bad"), movie("Breaking Bad", None));
        assert_eq!(
            seen("Breaking Bad (2008)"),
            movie("Breaking Bad", Some(2008))
        );
        assert_eq!(
            seen("Future Shock - CRB - CG.avi"),
            movie("Future Shock - CRB - CG", None)
        );
        assert_eq!(read("S01E01.mkv").title, "");
        assert_eq!(read("S01E01.mkv").episode, Some(1));
    }

    #[test]
    fn a_number_a_file_name_ends_with_is_its_place_in_a_series() {
        for (name, number) in [
            ("StarWars.1.mkv", Some(1)),
            ("StarWars.Part1.mkv", Some(1)),
            ("StarWars.part9.MKV", Some(9)),
            ("Star Wars Part 4.mp4", Some(4)),
            ("Star.Wars.Part.2.avi", Some(2)),
            ("Star_Wars_07.mkv", Some(7)),
            ("Star-Wars-10.m2ts", Some(10)),
            ("Star Wars 3 .mkv", Some(3)),
            // A raw stream's extension is digits too; a name that lost its extension still counts.
            ("StarWars.5.264", Some(5)),
            ("StarWars.6", Some(6)),
            // Years, tags, discs, words, and numbers that are the title or glued to it give none.
            ("The.Matrix.1999.mkv", None),
            ("The.Matrix.1999.1080p.BluRay.x264.mkv", None),
            ("Movie.CD1.mkv", None),
            ("Dune.Part.Two.mkv", None),
            ("Rocky2.mkv", None),
            ("StarWarsPart1.mkv", None),
            ("300.mkv", None),
            ("1917.mkv", None),
            ("StarWars.Part1000.mkv", None),
        ] {
            assert_eq!(series_number(name), number, "{name}");
        }
        // The number stays in the title looked up, as a numbered sequel's does.
        assert_eq!(seen("StarWars.Part1.mkv"), movie("StarWars Part 1", None));
    }

    #[test]
    fn a_numbered_file_names_its_series_by_the_name_before_its_number() {
        let named = |name: &str, number: u32| Some((name.to_string(), number));
        for n in 1..=5 {
            assert_eq!(
                numbered_name(&format!("Pines of the North {n}.mkv")),
                named("pines of the north", n)
            );
        }
        // However the name is written, and with or without Part, it is the same series.
        assert_eq!(numbered_name("StarWars.Part1.mkv"), named("starwars", 1));
        assert_eq!(numbered_name("starwars 2.mkv"), named("starwars", 2));
        assert_eq!(numbered_name("Star.Wars.Part.3.avi"), named("star wars", 3));
        assert_eq!(
            numbered_name("Star_Wars_-_Part-4.mkv"),
            named("star wars", 4)
        );
        assert_eq!(
            numbered_name("Pines of the North - 4.mkv"),
            named("pines of the north", 4)
        );
        // A word that ends with "part" is the name's.
        assert_eq!(numbered_name("Movie.Apart.2.mkv"), named("movie apart", 2));
        // A number with no name before it names no series.
        assert_eq!(numbered_name("-1.mkv"), None);
        assert_eq!(numbered_name("The.Matrix.1999.mkv"), None);
    }
}
