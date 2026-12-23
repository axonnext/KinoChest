pub use crate::Core::video_files::{VideoExtension, video_extension};
use crate::Core::{
    release_name::{self, explicit_season_episode},
    shelf,
};
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

/// What a library with no videos says of the files KinoChest finds: the extensions people know
/// best, and how many more there are (the counts are checked against the lists in
/// [`crate::Core::video_files`]).
pub const SUPPORTED_FILES_NOTE: &str = "Supported files: 210 kinds of video, from the earliest \
formats to 2026's: mp4, mkv, avi, mov, wmv, flv, webm, m4v, mpeg, mpg, ts, m2ts, vob, ogv, and \
196 more.";

/// Folder names (case-insensitive) that hold extras rather than the feature itself.
/// Matched only below the library root, so a library that is itself named `Extras` still scans.
pub(crate) const EXTRAS_DIR_NAMES: &[&str] = &[
    "sample",
    "samples",
    "trailer",
    "trailers",
    "featurette",
    "featurettes",
    "extras",
    "behind the scenes",
    "deleted scenes",
    "interviews",
];

/// Final filename tokens that mark a clip, whatever separator precedes them
/// (`Movie.sample.mkv`, `Dune.2021.Trailer.mp4`). Titles practically never end in these words.
pub(crate) const EXTRA_LAST_TOKENS: &[&str] = &["sample", "trailer", "teaser"];

/// Plex/Jellyfin-style `-suffix` markers (`Movie (2010)-featurette.mkv`). These words are common
/// in real titles (`The Interview`, `The Big Short`), so they only count after a hyphen.
const EXTRA_HYPHEN_SUFFIXES: &[&str] = &[
    "sample",
    "trailer",
    "teaser",
    "featurette",
    "behindthescenes",
    "deleted",
    "deletedscene",
    "interview",
    "scene",
    "short",
    "other",
];

/// Folder names (case-insensitive) that are system, trash, or NAS metadata areas and never
/// contain library videos: Windows' recycle bin and volume data, a Synology's or QNAP's recycle
/// bins, snapshots, and thumbnails, a NetApp's snapshots, the trash and scratch folders a Mac
/// leaves on a share (AFP), and `lost+found`. Names starting with `.` (hidden, `.Trash-1000`,
/// `.snapshot`, AppleDouble `._x`) are skipped as well.
const IGNORED_DIR_NAMES: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "@eadir",
    "#recycle",
    "@recycle",
    "#snapshot",
    "@recently-snapshot",
    "~snapshot",
    "network trash folder",
    "temporary items",
    "lost+found",
];

/// Structured result of parsing a local video file's filename (and parent directories when needed).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedMediaFilename {
    /// The movie's title, or for an episode the show's.
    pub title: String,
    pub year: Option<String>,
    /// The season, when the name or its folder gives one. An episode without one is numbered
    /// only within its show (`Episode 4`), and is kept without a season.
    pub season: Option<u32>,
    /// The episode number. A file with one is a TV episode.
    pub episode: Option<u32>,
    /// The episode's own title after a single explicit code, or before
    /// the show's name in a numbered listing.
    pub episode_title: Option<String>,
}

impl ParsedMediaFilename {
    /// A TV episode: the name gives an episode number (with or without a season).
    pub fn is_episode(&self) -> bool {
        self.episode.is_some()
    }
}

/// True for directory or file names the scanner must not descend into or catalog:
/// hidden entries (leading `.`) and known system / trash / NAS metadata folders.
pub fn is_ignored_entry_name(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_lowercase();
    IGNORED_DIR_NAMES.contains(&lower.as_str())
}

/// Strips trailing digits so `trailer2` and `sample01` still match their marker word.
fn strip_trailing_digits(token: &str) -> &str {
    token.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// Returns true if a file looks like a sample, trailer, teaser, featurette, or other extra:
/// either by a marker at the end of its filename, a `sample-` scene prefix, or because it sits
/// in an extras folder somewhere below `library_root`.
pub fn is_sample_or_extra(path: &Path, library_root: &Path) -> bool {
    video_kind(path, library_root) != VideoKind::Regular
}

/// A folder named Extras can contain a show of that name or numbered
/// specials. A filename marker or a specific clips folder is stronger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum VideoKind {
    Regular,
    ExtrasFolder,
    Clip,
}

pub(crate) fn video_kind(path: &Path, library_root: &Path) -> VideoKind {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let last_token = stem
        .split(['.', '-', '_', ' ', '(', ')', '[', ']'])
        .rfind(|t| !t.is_empty())
        .map(strip_trailing_digits)
        .unwrap_or("");
    if EXTRA_LAST_TOKENS.contains(&last_token) {
        return VideoKind::Clip;
    }

    if let Some((_, suffix)) = stem.rsplit_once('-') {
        let normalized: String = suffix
            .chars()
            .filter(|c| !matches!(c, ' ' | '_' | '.'))
            .collect();
        if EXTRA_HYPHEN_SUFFIXES.contains(&strip_trailing_digits(&normalized)) {
            return VideoKind::Clip;
        }
    }

    if stem.starts_with("sample-") {
        return VideoKind::Clip;
    }

    let relative = path.strip_prefix(library_root).unwrap_or(path);
    let mut kind = VideoKind::Regular;
    if let Some(dirs) = relative.parent() {
        for component in dirs.components() {
            let name = component.as_os_str().to_string_lossy();
            if name.eq_ignore_ascii_case("extras") {
                kind = VideoKind::ExtrasFolder;
            } else if EXTRAS_DIR_NAMES
                .iter()
                .any(|d| name.eq_ignore_ascii_case(d))
            {
                return VideoKind::Clip;
            }
        }
    }
    kind
}

fn season_folder_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:season|series|saison|staffel|temporada|s)[ ._-]*0*(\d{1,3})$").unwrap()
    })
}

fn specials_folder_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^specials?$").unwrap())
}

/// An episode word without a season. Accept the release reader's `Ep #36` and `Ep02v2`
/// spellings too, without treating a lone release tag such as `E411` as an episode.
fn episode_word_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:episode|ep)[ ._-]*#?[ ._]*0*(\d{1,4})(?:v\d)?\b").unwrap()
    })
}

/// A leading episode number as used inside `Season NN` folders: `01 - Title.mkv`, `E01.Title.mkv`.
fn leading_episode_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:ep?)?\s*0*(\d{1,3})(?:\s*[-–—._ ]|$)").unwrap())
}

/// A year (1870–2099) standing on its own: `(1988)`, `.1977.`, but not the `1080` of `1080p`.
fn year_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:18[7-9]\d|19\d\d|20\d\d)\b").unwrap())
}

/// The episode number of a file numbered only within its show, with no season: `Episode 4`,
/// `Ep 04`. Not when a year follows the number: `Star Wars Episode 4 - A New Hope (1977)` names
/// a movie, while an episode gives its show's year first (`Northern Lanterns (1988) Episode 1`).
fn bare_episode_number(raw_filename: &str) -> Option<u32> {
    let caps = episode_word_regex().captures(raw_filename)?;
    let after = &raw_filename[caps.get(0)?.end()..];
    if year_regex()
        .find_iter(after)
        .any(|year| !release_name::in_date_or_tag(after, year.start()))
    {
        return None;
    }
    caps.get(1)?.as_str().parse().ok()
}

/// A list number in front of a name: the `1. ` of `1. Crossroads - Northern Lanterns`.
fn leading_ordinal_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{1,3}\.\s+").unwrap())
}

/// Splits the title of an episode numbered only within its show into the show and the
/// episode's own title. A name such as `1. Crossroads - Northern Lanterns (1988) Episode 1` gives
/// the list number, then the episode's title, then the show's beside its year:
/// `1. Crossroads - Northern Lanterns` → (`Northern Lanterns`, `Crossroads`). A title without ` - `
/// is the show's alone.
fn show_and_episode_title(title: &str) -> (String, Option<String>) {
    let title = leading_ordinal_regex().replace(title.trim(), "");
    match title.rsplit_once(" - ") {
        Some((episode_title, show))
            if !show.trim().is_empty() && !episode_title.trim().is_empty() =>
        {
            (
                show.trim().to_string(),
                Some(episode_title.trim().to_string()),
            )
        }
        _ => (title.trim().to_string(), None),
    }
}

/// A leading episode marker leaves no show title before it, even if the episode has
/// its own name after the number (`Episode 3 - The Return.mkv`).
fn starts_with_episode_marker(title: &str) -> bool {
    episode_word_regex()
        .find(title.trim_start())
        .is_some_and(|m| m.start() == 0)
}

fn episode_word_number(raw_filename: &str) -> Option<u32> {
    episode_word_regex()
        .captures(raw_filename)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

fn leading_episode_number(file_stem: &str) -> Option<u32> {
    leading_episode_num_regex()
        .captures(file_stem.trim())?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

/// Season number implied by a parent folder named `Season 05`, `S5`, `Series 2`, or `Specials` (0).
pub(crate) fn season_from_folder_name(name: &str) -> Option<u32> {
    let trimmed = name.trim();
    if specials_folder_regex().is_match(trimmed) {
        return Some(0);
    }
    season_folder_regex()
        .captures(trimmed)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

fn cleaned_title(raw: &str) -> String {
    raw.replace(['.', '_'], " ").trim().to_string()
}

/// A title without a separator left on its end: `The Visitor.` from `The Visitor.1979.DVDRIP.mkv`,
/// whose title is spaced but its tags dotted.
fn without_trailing_separators(title: &str) -> String {
    title
        .trim_end_matches(|c: char| c == '.' || c == '_' || c == '-' || c.is_whitespace())
        .trim_start()
        .to_string()
}

/// A title without the uploaders' and groups' tags release names end with, written after
/// ` - ` in capitals: `Future Shock` from `Future Shock - CRB - CG`. A tag is two to five
/// capital letters or digits, at least one of them a letter.
fn without_release_tags(title: &str) -> String {
    let mut title = title.trim();
    while let Some((rest, tag)) = title.rsplit_once(" - ") {
        let tag = tag.trim();
        let is_tag = (2..=5).contains(&tag.len())
            && tag
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && tag.chars().any(|c| c.is_ascii_uppercase());
        if !is_tag || rest.trim().is_empty() {
            break;
        }
        title = rest.trim_end();
    }
    title.to_string()
}

/// Title (and year) parsed from a show folder name such as `Breaking Bad (2008)`.
fn title_from_folder(name: &str) -> (String, Option<String>) {
    let named = release_name::read_folder(name);
    let title = without_trailing_separators(&named.title);
    let title = if title.is_empty() {
        cleaned_title(name)
    } else {
        title
    };
    (title, named.year.map(|year| year.to_string()))
}

/// A dated library or collection may hold unrelated productions. Only
/// use its year when the episode also names the same show.
fn matching_folder_year(dir: Option<&Path>, title: &str) -> Option<String> {
    let name = dir?.file_name()?.to_str()?;
    if !name.bytes().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let (folder_title, year) = title_from_folder(name);
    year.filter(|_| shelf::search_key(&folder_title) == shelf::search_key(title))
}

/// In a matching show folder, "Babylon.5.1x6" means "Babylon 5 1x6".
/// Without that evidence keep ambiguous decimals such as "5.1x6" as audio.
/// Only the working copy of the separator changes, never the stored path.
fn separate_show_number(filename: &mut String, show_dir: Option<&Path>) {
    let Some(dir) = show_dir.and_then(Path::file_name).and_then(|s| s.to_str()) else {
        return;
    };
    let Some(at) = filename.as_bytes().windows(5).position(|part| {
        matches!(
            part,
            [b'0'..=b'9', b'.', b'0' | b'1', b'x' | b'X', b'0'..=b'9']
        )
    }) else {
        return;
    };
    let prefix = cleaned_title(&filename[..=at]);
    let (folder_title, _) = title_from_folder(dir);
    if !prefix.is_empty() && shelf::search_key(&prefix) == shelf::search_key(&folder_title) {
        filename.replace_range(at + 1..at + 2, " ");
    }
}

/// Read the title only after the label that supplied the episode number.
/// Reuse the explicit code checks for tags and ranges. An episode that
/// has no season keeps that distinction in the catalogue.
fn numbered_file_title(
    stem: &str,
    season: Option<u32>,
    episode: u32,
    leading: bool,
) -> Option<String> {
    let stem = stem.trim_start();
    let rest = if let Some((n, tail)) =
        season.and_then(|s| release_name::dotted_episode_in_season(stem, s))
        && n == episode
    {
        tail
    } else if leading
        && let Some(label) = leading_episode_num_regex()
            .captures(stem)
            .and_then(|c| c.get(1))
    {
        &stem[label.end()..]
    } else {
        let label = episode_word_regex().captures(stem)?;
        if label.get(1)?.as_str().parse::<u32>().ok()? != episode {
            return None;
        }
        &stem[label.get(0)?.end()..]
    };
    if !rest.starts_with([' ', '.', '-', '–', '—']) {
        return None;
    }
    // Two bare numbers may be a range or date. Only a separated dash
    // before the second number can introduce a numeric subtitle.
    let rest = rest.trim_start_matches([' ', '.']);
    if rest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let tail = rest.trim_start_matches([' ', '.', '-', '–', '—']);
    if tail.is_empty() {
        return None;
    }
    release_name::numbered_episode_title(season.unwrap_or(0), episode, tail)
}

/// Parses a video path into a clean title, optional year, and optional season/episode numbers.
///
/// Precedence for season/episode:
/// 1. An explicit token in the filename (`S05E14`, `2x05`, `Season 1 Episode 2`).
/// 2. Inside a season folder, use an episode code before treating leading
///    digits as an episode. A number can be part of the title or an air date.
/// 3. The season the release name gives (see [`release_name`]), with its episode or an
///    `Episode N`.
/// 4. `Episode N` alone: an episode with no season (see [`bare_episode_number`]). Its show is
///    the part of the title beside the year (see [`show_and_episode_title`]), or the folder's
///    name for a file named only `Episode N`.
///
/// Anything else is a movie, even when the release name gives an episode number on its own: a
/// release tag such as `x264-E411` reads as episode 411.
///
/// Show title inside a season folder comes from the folder above it, except when that folder is
/// the library root itself and the filename already names the show before its episode marker
/// (`<library>/Season 1/Show.Name.S01E01.mkv` or `Show Name Episode 1.mkv`).
pub fn parse_video_path(path: &Path, library_root: Option<&Path>) -> ParsedMediaFilename {
    // In filenames an underscore separates words. Regex word boundaries otherwise
    // treat it as part of the word, hiding codes such as `Show_2x05_Pilot`.
    let mut raw_filename = path
        .file_name()
        .map(|n| n.to_string_lossy().replace('_', " "))
        .unwrap_or_else(|| "unknown".to_string());
    let file_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let parent = path.parent();
    let folder_season = parent
        .and_then(|p| p.file_name())
        .and_then(|n| season_from_folder_name(&n.to_string_lossy()));
    let show_dir = if folder_season.is_some() {
        parent.and_then(Path::parent)
    } else {
        parent
    };
    separate_show_number(&mut raw_filename, show_dir);
    let named = release_name::read_file(&raw_filename);
    let mut named_title = without_release_tags(&without_trailing_separators(&named.title));
    let named_season = named.season;
    let named_episode = named.episode;
    let mut year = named.year.map(|year| year.to_string());

    let explicit = explicit_season_episode(&raw_filename);
    // In "Space 1999 (1975)/Space.1999.S01E05", the file's apparent
    // year completes the title. Require the full name and a distinct
    // folder year before changing what the file tells us.
    if explicit.is_some()
        && !named_title.is_empty()
        && let Some(y) = year.as_deref()
        && let Some(dir) = show_dir.and_then(Path::file_name).and_then(|n| n.to_str())
        && dir.contains(y)
        && let (folder_title, Some(folder_year)) = title_from_folder(dir)
        && folder_year != y
        && shelf::search_key(&folder_title) == shelf::search_key(&format!("{named_title} {y}"))
    {
        named_title = folder_title;
        year = Some(folder_year);
    }
    let dotted = release_name::starts_with_dotted_episode(&file_stem, &named);
    let spaced = Path::new(&raw_filename)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let undated = release_name::after_air_date(spaced);
    let leading = folder_season.and_then(|s| {
        release_name::dotted_episode_in_season(undated, s)
            .map(|(episode, _)| episode)
            .or_else(|| leading_episode_number(undated))
            .or_else(|| {
                if starts_with_episode_marker(undated) {
                    episode_word_number(undated)
                } else {
                    None
                }
            })
    });
    // A zero-padded track number introduces the episode's own title.
    let padded = undated.trim_start().as_bytes().starts_with(b"0")
        && undated
            .trim_start()
            .as_bytes()
            .get(1)
            .is_some_and(u8::is_ascii_digit)
        && undated
            .trim_start()
            .split_once(['-', '–', '—'])
            .is_some_and(|(n, _)| n.trim_end().bytes().all(|c| c.is_ascii_digit()));
    let numbered_show = !padded
        && leading.is_some()
        && undated
            .trim_start()
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit)
        && release_name::has_episode_code(&raw_filename, named_episode);

    let mut bare_episode = false;
    let (season, episode) = if let Some((s, e)) = explicit {
        (Some(s), Some(e))
    } else if let Some(s) = folder_season {
        let e = named_episode
            .filter(|_| dotted || numbered_show)
            .or(leading)
            .or_else(|| episode_word_number(&raw_filename))
            .or(named_episode);
        (Some(s), e)
    } else if let Some(s) = named_season {
        let e = named_episode.or_else(|| episode_word_number(&raw_filename));
        (Some(s), e)
    } else if let Some(e) = bare_episode_number(&raw_filename) {
        bare_episode = true;
        (None, Some(e))
    } else {
        (None, None)
    };

    let mut title = if episode.is_none()
        && named_episode.is_some()
        && episode_word_regex().is_match(&raw_filename)
    {
        // The year after "Episode N" made this a film. Keep its full title,
        // otherwise all films in the sequence are looked up under one name.
        without_release_tags(&without_trailing_separators(&release_name::movie_title(
            &raw_filename,
        )))
    } else {
        named_title.clone()
    };
    let mut episode_title = named
        .episode_title
        .or_else(|| {
            let episode = episode?;
            if explicit.is_some() || (folder_season.is_none() && !bare_episode && !dotted) {
                return None;
            }
            numbered_file_title(undated, season, episode, leading == Some(episode))
        })
        .as_deref()
        .map(without_release_tags)
        .filter(|title| !title.is_empty());
    if folder_season.is_none()
        && episode.is_some()
        && (dotted || title.is_empty() || (bare_episode && starts_with_episode_marker(&title)))
    {
        // A show can contain `S02E03.mkv` directly, without a Season 02 folder.
        // Its siblings must inherit the same show name instead of their individual codes.
        if let Some(dir) = parent
            && let Some(name) = dir.file_name()
        {
            let name = name.to_string_lossy();
            let (folder_title, folder_year) = title_from_folder(&name);
            // A library can be the show folder itself. A code alone
            // gives no reason to call the show "Television" or "2024".
            // Accept a dated show name such as "Meadow (2019)" here.
            let dated_show = folder_year.as_ref().is_some_and(|y| {
                !folder_title.is_empty()
                    && (name.ends_with(&format!("({y})")) || name.ends_with(&format!("[{y}]")))
            });
            if Some(dir) != library_root || dated_show {
                title = folder_title;
                year = year.or(folder_year);
            }
        }
    } else if folder_season.is_none() && episode.is_some() {
        if bare_episode {
            let (show, own_title) = show_and_episode_title(&title);
            title = show;
            episode_title = own_title.or(episode_title);
        }
        year = year.or_else(|| matching_folder_year(parent, &title));
    }
    if folder_season.is_some() {
        let show_dir_is_root = match (show_dir, library_root) {
            (Some(dir), Some(root)) => dir == root,
            _ => false,
        };
        let filename_names_show = !named_title.is_empty()
            && (explicit.is_some()
                || (episode.is_some()
                    && (leading.is_none() || numbered_show)
                    && !starts_with_episode_marker(undated)
                    && (named_episode.is_some() || episode_word_regex().is_match(&raw_filename))));
        if show_dir_is_root && filename_names_show {
            if episode.is_some() {
                year = year.or_else(|| matching_folder_year(show_dir, &title));
            }
        } else if let Some(dir) = show_dir
            && let Some(name) = dir.file_name()
        {
            let (folder_title, folder_year) = title_from_folder(&name.to_string_lossy());
            if !folder_title.is_empty() {
                title = folder_title;
            }
            // A file numbered within a season can name a year in its
            // episode title. If the file gives no show of its own,
            // prefer the year known from the show folder.
            year = if filename_names_show || episode.is_none() {
                year.or(folder_year)
            } else {
                folder_year
            };
        }
    }

    if title.is_empty() {
        title = cleaned_title(&file_stem);
    }
    if title.is_empty() {
        title = "Unknown".to_string();
    }

    ParsedMediaFilename {
        title,
        year,
        season,
        episode,
        episode_title,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn explicit_codes_keep_the_episode_title_separate_from_the_show_and_tags() {
        for file in [
            "Meadow.S02E05.A.New.Day.1080p.WEB-DL.x264-GROUP.mkv",
            "Meadow_2x05_A_New_Day_[720p].mp4",
            "Meadow/Season 2/S02E05 - A New Day - ABC.mkv",
            "Meadow - 2x05 - A New Day.mkv",
        ] {
            let p = parse(file);
            assert_eq!(p.title, "Meadow", "{file}");
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some("A New Day"), "{file}");
        }
    }

    #[test]
    fn separated_and_written_episode_codes_keep_the_same_title() {
        for code in [
            "S2 E5",
            "S02.E05",
            "S02 - E05",
            "S2 Ep 5",
            "S2 Ep. #05",
            "S02,_Episode_05",
            "Season 2 Episode 5",
            "Season 02, Episode #05",
            "Series 2 Ep 5",
            "Season 2 - 05",
            "Series 2, 05",
            "Season 2.05",
            "S0205",
            "2x5",
            "02x05",
        ] {
            for file in [
                format!("Meadow.2018.{code}.A.New.Day.1080p.WEB-DL.mkv"),
                format!("Meadow (2018)/Season 1/{code} - A New Day - ABC.mp4"),
            ] {
                let p = parse(&file);
                assert_eq!(p.title, "Meadow", "{file}");
                assert_eq!(p.year.as_deref(), Some("2018"), "{file}");
                assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
                assert_eq!(p.episode_title.as_deref(), Some("A New Day"), "{file}");
            }
        }
    }

    #[test]
    fn written_episode_ranges_and_tag_only_suffixes_have_no_episode_title() {
        for suffix in [
            "Season 2 Episode 5 and 6 - A New Day",
            "Season 2 Episode 5 to 07 - A New Day",
            "S02 E05 - E 6 - A New Day",
            "S02 Ep 05 - Episode #06 - A New Day",
            "S02.E05.E06.A.New.Day",
            "2x5 x 6 - A New Day",
            "Season 2 Episode 05.1080p.WEB-DL.x264",
            "S2 Ep 5 - [Group]",
            "Series 2 Ep 5 - ABC",
        ] {
            let p = parse(&format!("Meadow {suffix}.mkv"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{suffix}");
            assert_eq!(p.episode_title, None, "{suffix}");
        }
        let p = parse("Meadow S2 E5 - And Then We Met.mkv");
        assert_eq!(p.episode_title.as_deref(), Some("And Then We Met"));
    }

    #[test]
    fn release_noise_and_multi_episode_titles_are_not_episode_names() {
        for suffix in [
            "S02E05.1080p.WEB-DL.x264-GROUP",
            "S02E05 - [Group]",
            "S02E05 - ABC",
            "S02E05v2",
            "S02E05E06 - A New Day",
            "S02E05 - S02E06 - A New Day",
            "S02E05-06.A.New.Day",
            "2x05x06.A.New.Day",
            "2x05 - 2x06 - A New Day",
            "2x05 - 06 - A New Day",
        ] {
            let p = parse(&format!("Meadow.{suffix}.mkv"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{suffix}");
            assert_eq!(p.episode_title, None, "{suffix}");
        }
    }

    #[test]
    fn compact_season_codes_override_folders() {
        for code in ["S0205", "S02 05"] {
            let p = parse(&format!("Meadow/Season 1/Meadow {code}.mkv"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{code}");
        }
    }

    #[test]
    fn written_file_only_numbers_override_folders() {
        for code in ["Season 2 - 05", "Season 2 05", "S2 - 05"] {
            let p = parse(&format!("Meadow/Season 1/Meadow {code}.mkv"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{code}");
        }
    }

    #[test]
    fn numbered_files_in_season_folders_keep_their_searchable_titles() {
        for (filename, title) in [
            ("05 - New Snow.1080p.mkv", "New Snow"),
            ("E05 - New Snow.mkv", "New Snow"),
            ("Episode 5 - New Snow.mkv", "New Snow"),
            ("02.05 - New Snow (1984).mkv", "New Snow (1984)"),
            ("05 - 24 Hours (1984).mkv", "24 Hours (1984)"),
        ] {
            let p = parse(&format!("Meadow (1995)/Season 2/{filename}"));
            assert_eq!(p.title, "Meadow", "{filename}");
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{filename}");
            assert_eq!(p.year.as_deref(), Some("1995"), "{filename}");
            assert_eq!(p.episode_title.as_deref(), Some(title), "{filename}");
        }
        for name in [
            "05 - 06 - The Return",
            "05 - Episode 6",
            "05 - 1080p",
            "05 - 06",
        ] {
            let p = parse(&format!("Meadow/Season 2/{name}.mkv"));
            assert_eq!(p.episode_title, None, "{name}");
        }
        assert!(!parse("05 - New Snow.mkv").is_episode());
    }

    #[test]
    fn season_folder_titles_accept_dots_spaces_and_unicode_dashes() {
        for file in [
            "05 – The River.mkv",
            "05 — The River.mkv",
            "05—The River.mkv",
            "05.The.River.1080p.mkv",
            "05_The_River.mkv",
            "E05.The.River.mkv",
            "Episode 5 The River.mkv",
            "02.05 — The River.mkv",
        ] {
            let p = parse(&format!("Meadow (2018)/Season 2/{file}"));
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("Meadow", Some("2018")),
                "{file}"
            );
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some("The River"), "{file}");
        }
        let p = parse("Meadow — S02E05 — The River.mkv");
        assert_eq!(p.title, "Meadow");
        assert_eq!(p.episode_title.as_deref(), Some("The River"));
        for dash in ["–", "—"] {
            let p = parse(&format!(
                "Meadow (2018)/Season 2/02.05 {dash} The River (1984).mkv"
            ));
            assert_eq!((p.episode, p.year.as_deref()), (Some(5), Some("2018")));
            assert_eq!(p.episode_title.as_deref(), Some("The River (1984)"));
        }
        for file in [
            "05 – Episode 8",
            "05 — 06 — The River",
            "05.1080p",
            "05 – [Group]",
        ] {
            let p = parse(&format!("Meadow (2018)/Season 2/{file}.mkv"));
            assert_eq!(p.episode, Some(5), "{file}");
            assert_eq!(p.episode_title, None, "{file}");
        }
    }

    #[test]
    fn dotted_labels_keep_their_number_and_title_before_years_and_provider_tags() {
        for (file, title) in [
            ("02.05.The.River.mkv", "The River"),
            ("Season 2/02.05 The River.mkv", "The River"),
            ("Season 2/2.05—The River.mkv", "The River"),
            ("Season 2/02.05_The_River_(1984).mkv", "The River (1984)"),
            ("Season 2/02.05.The.River.{tvdb-1999}.mkv", "The River"),
            ("Season 2/02.05 {tmdb-1999} - The River.mkv", "The River"),
            ("Season 2/02.05.The.River.1920.x.1080.mkv", "The River"),
            (
                "Season 2/02.05.New Snow - Part One.mkv",
                "New Snow - Part One",
            ),
        ] {
            let p = parse(&format!("Meadow (1995)/{file}"));
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("Meadow", Some("1995")),
                "{file}"
            );
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some(title), "{file}");
        }
        for file in [
            "02.05.06",
            "02.05.1080p",
            "02.05 – 06 – The River",
            "02.05 - E06",
        ] {
            let p = parse(&format!("Meadow (1995)/Season 2/{file}.mkv"));
            assert_eq!(p.episode_title, None, "{file}");
        }
        assert!(!parse("Meadow/Season 2/02.05.2020.mkv").is_episode());
        let p = parse("Meadow (1995)/Season 2/02.05.2020–03–Pilot.mkv");
        assert_eq!(
            (p.episode, p.episode_title.as_deref()),
            (Some(3), Some("Pilot"))
        );
        assert!(!parse("02.05.The.River.(1984).mkv").is_episode());
    }

    #[test]
    fn an_episode_word_can_introduce_a_title_without_implying_a_season() {
        for file in [
            "Episode 5 - The River.mkv",
            "Meadow Episode 5 - The River.mkv",
            "Meadow.Ep.05.The.River.1080p.mkv",
            "Meadow Ep 5v2 - The River.mkv",
        ] {
            let p = parse(&format!("Meadow (1995)/{file}"));
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("Meadow", Some("1995")),
                "{file}"
            );
            assert_eq!((p.season, p.episode), (None, Some(5)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some("The River"), "{file}");
        }
        for tail in [
            "of 10",
            "of.10",
            "and 6 - The River",
            "- 06 - The River",
            "- 1080p",
            "[720p]",
        ] {
            let p = parse(&format!("Meadow (1995)/Episode 5 {tail}.mkv"));
            assert_eq!(p.episode_title, None, "{tail}");
        }
        assert!(!parse("Meadow Episode 5 - The River (1984).mkv").is_episode());
    }

    #[test]
    fn dotted_and_typographic_resolutions_do_not_supply_a_year() {
        for size in ["1920.x.1080", "1920×1080", "1920 × 808"] {
            let p = parse(&format!("Meadow.Episode.5.The.River.{size}.mkv"));
            assert_eq!((p.title.as_str(), p.year), ("Meadow", None), "{size}");
            assert_eq!((p.season, p.episode), (None, Some(5)), "{size}");
            assert_eq!(p.episode_title.as_deref(), Some("The River"), "{size}");
            let film = parse(&format!("A.Film.2018.{size}.mkv"));
            assert_eq!(
                (film.title.as_str(), film.year.as_deref()),
                ("A Film", Some("2018")),
                "{size}"
            );
            assert!(!film.is_episode(), "{size}");
        }
    }

    #[test]
    fn provider_tags_do_not_hide_or_supply_an_episode_title() {
        for file in [
            "Meadow.2015.{tvdb-12345}.S2E5.The.River.mkv",
            "Meadow [tmdb-1999] (2015) S02E05 - The River.mkv",
            "Meadow (2015) {imdb-tt1234567} 2x05 - The River.1080p.mkv",
            "Meadow (2015) 2x05 {tvdb-1999} - The River.mkv",
            "Meadow.2015.[tvdb-123].S2E5.The.River.{tmdb-987}.1080p.mkv",
        ] {
            let p = parse(file);
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("Meadow", Some("2015")),
                "{file}"
            );
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some("The River"), "{file}");
        }
        for file in [
            "Meadow {tvdb-12345} S2E5 [tmdb-1999].mkv",
            "Meadow [tmdb-1999] S2E5 - E06 - The River.mkv",
            "Meadow S02E05 {tvdb-1999} 1080p.mkv",
        ] {
            let p = parse(file);
            assert_eq!(p.episode_title, None, "{file}");
            assert_eq!(p.year, None, "{file}");
        }
    }

    #[test]
    fn padded_episode_number_precedes_subtitle() {
        for file in ["01 - Episode 8", "01 - E03", "01 - Ep 04"] {
            let p = parse(&format!("Meadow/Season 2/{file}.mkv"));
            assert_eq!(p.episode, Some(1), "{file}");
        }
    }

    use super::*;

    fn parse(p: &str) -> ParsedMediaFilename {
        parse_video_path(Path::new(p), None)
    }

    #[test]
    fn the_empty_librarys_note_counts_every_extension() {
        use crate::Core::video_files::{SHARED_VIDEO_EXTENSIONS, VIDEO_EXTENSIONS};
        let total = VIDEO_EXTENSIONS.len() + SHARED_VIDEO_EXTENSIONS.len();
        assert!(
            SUPPORTED_FILES_NOTE.contains(&format!("{total} kinds of video")),
            "{total}"
        );
        let named = [
            "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpeg", "mpg", "ts", "m2ts",
            "vob", "ogv",
        ];
        assert!(SUPPORTED_FILES_NOTE.contains(&named.join(", ")));
        assert!(SUPPORTED_FILES_NOTE.contains(&format!("and {} more.", total - named.len())));
        for extension in named {
            let path = format!("x.{extension}");
            assert_ne!(video_extension(Path::new(&path)), VideoExtension::No);
        }
    }

    #[test]
    fn parses_standard_movie_filename() {
        let p = parse("/movies/The.Matrix.1999.1080p.BluRay.x264.mkv");
        assert_eq!(p.title, "The Matrix");
        assert_eq!(p.year.as_deref(), Some("1999"));
        assert_eq!(p.season, None);
        assert_eq!(p.episode, None);
    }

    #[test]
    fn parses_standard_tv_episode_filename() {
        let p = parse("/tv/Breaking.Bad.S05E14.Ozymandias.1080p.mkv");
        assert_eq!(p.title, "Breaking Bad");
        assert_eq!(p.season, Some(5));
        assert_eq!(p.episode, Some(14));
    }

    #[test]
    fn parses_nested_season_folder_hierarchy() {
        // An episode titled `1.23.45` in a season folder: the season folder decides.
        let p = parse("/tv/Chernobyl/Season 01/01 - 1.23.45.mkv");
        assert_eq!(p.title, "Chernobyl");
        assert_eq!(p.season, Some(1));
        assert_eq!(p.episode, Some(1));
    }

    #[test]
    fn resolution_strings_are_not_episode_codes() {
        for path in [
            "/movies/Inception.2010.1920x1080.mkv",
            "/movies/Old.Movie.1962.720x480.avi",
            "/movies/Inception (2010) 1280x720.mkv",
        ] {
            let p = parse(path);
            assert_eq!((p.season, p.episode), (None, None), "{path}");
        }
        let p = parse("/movies/Inception.2010.1920x1080.mkv");
        assert_eq!(p.title, "Inception");
        assert_eq!(p.year.as_deref(), Some("2010"));
    }

    #[test]
    fn parses_nxnn_episode_codes() {
        let p = parse("/tv/Friends/Season 02/Friends.2x05.The.One.With.Five.Steaks.mkv");
        assert_eq!((p.season, p.episode), (Some(2), Some(5)));
        assert_eq!(p.title, "Friends");
    }

    #[test]
    fn a_number_in_the_show_title_cannot_override_the_episode_in_a_season_folder() {
        let root = Path::new("library");
        for (file, title, number) in [
            ("21 Jump Street Episode 7.mkv", "21 Jump Street", 7),
            ("24 - E03.mkv", "24", 3),
            ("7_Days_Ep_02.mkv", "7 Days", 2),
            ("01 - 1.23.45.mkv", "library", 1),
            ("E02 - Episode 3.mkv", "library", 2),
        ] {
            let parsed = parse_video_path(&root.join("Season 2").join(file), Some(root));
            assert_eq!(
                (parsed.season, parsed.episode),
                (Some(2), Some(number)),
                "{file}"
            );
            assert_eq!(parsed.title, title, "{file}");
        }
    }

    #[test]
    fn dated_files_use_the_episode_after_the_air_date_in_a_season_folder() {
        let root = Path::new("library");
        for (file, title) in [
            ("10.30.2023 News Show Episode 3.mkv", "News Show"),
            ("12-05-2023 - E03.mkv", "library"),
            ("2022-04-06 Episode 3.mkv", "library"),
            ("05.02.2022 - 03 - Pilot.mkv", "library"),
        ] {
            let parsed = parse_video_path(&root.join("Season 1").join(file), Some(root));
            assert_eq!(
                (parsed.season, parsed.episode),
                (Some(1), Some(3)),
                "{file}"
            );
            assert_eq!(parsed.title, title, "{file}");
        }
    }

    #[test]
    fn dotted_episode_numbers_use_the_show_folder_and_the_episode_after_the_dot() {
        let root = Path::new("library");
        for (file, season) in [
            ("Season 01/1.05 - Missing.mkv", 1),
            ("Specials/00.05 - Missing.mkv", 0),
            ("1.05 - Missing.mkv", 1),
        ] {
            let p = parse_video_path(&root.join("Meadow (1995)").join(file), Some(root));
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("Meadow", Some("1995")),
                "{file}"
            );
            assert_eq!((p.season, p.episode), (Some(season), Some(5)), "{file}");
        }
    }

    #[test]
    fn a_dated_subtitle_cannot_turn_the_dotted_season_into_the_episode() {
        for file in [
            "02.05 - New Snow (1984).mkv",
            "2.05 - 1984 Days.mkv",
            "02.05 - New Snow 2020-10-22.mkv",
            "02.05 - New Snow 1920 x 1080.mkv",
            "02.04.2020 - 05 - New Snow.mkv",
        ] {
            let p = parse(&format!("Meadow (1995)/Season 2/{file}"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.year.as_deref(), Some("1995"), "{file}");
        }
        assert!(!parse("02.05 - A Film (1984).mkv").is_episode());
    }

    #[test]
    fn a_dotted_episode_code_needs_no_subtitle_to_identify_the_episode() {
        let root = Path::new("library");
        for (file, season) in [
            ("Season 01/1.05.mkv", 1),
            ("Specials/00.05.mp4", 0),
            ("2.05.mkv", 2),
        ] {
            let p = parse_video_path(&root.join("Meadow (1995)").join(file), Some(root));
            assert_eq!((p.season, p.episode), (Some(season), Some(5)), "{file}");
            assert_eq!(p.title, "Meadow", "{file}");
            assert_eq!(p.year.as_deref(), Some("1995"), "{file}");
        }
    }

    #[test]
    fn repeated_x_codes_keep_the_first_episode_in_the_file() {
        for file in ["Meadow.2x05x06.mkv", "Meadow - 02X05X06X07.mkv"] {
            let p = parse(file);
            assert_eq!(
                (p.title.as_str(), p.season, p.episode),
                ("Meadow", Some(2), Some(5))
            );
        }
    }

    #[test]
    fn a_number_can_start_an_episode_title_without_starting_a_range() {
        for (file, title) in [
            ("S2E5 - 24 Hours (1984).mkv", "24 Hours (1984)"),
            ("Meadow.02x05.24.Hours.1080p.mkv", "24 Hours"),
            ("Season 2/Meadow.2x5.24.Hours.2020-10-22.mkv", "24 Hours"),
            ("S02E05 - 1984 Days.mkv", "1984 Days"),
        ] {
            let p = parse(&format!("Meadow (1995)/{file}"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.year.as_deref(), Some("1995"), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some(title), "{file}");
        }
        for file in [
            "S2E5 - 6 - New Snow (1984).mkv",
            "02x05 - 06 New Snow.mkv",
            "S2E5 - 6 to 7 - New Snow.mkv",
            "S2E5 - 24.mkv",
        ] {
            let p = parse(&format!("Meadow (1995)/{file}"));
            assert_eq!(p.episode_title, None, "{file}");
            assert_eq!(p.year.as_deref(), Some("1995"), "{file}");
        }
    }

    #[test]
    fn bracketed_episode_codes_and_show_years_leave_the_subtitle_searchable() {
        for file in [
            "Meadow.1995.[S2E5].The.River.1080p.mkv",
            "Meadow (1995) (02x05) - The River.mkv",
            "Meadow.S2E5.(1995).The.River.mkv",
            "Meadow 2x5 [1995] - The River.mkv",
            "Meadow [S02E05] (1995) {tvdb-123} - The River.mkv",
            "Meadow (2x5) [1995] — The River.WEB-DL.mkv",
        ] {
            let p = parse(file);
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("Meadow", Some("1995")),
                "{file}"
            );
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some("The River"), "{file}");
        }
        let p = parse("Meadow.[S02E05].1995.The.River.mkv");
        assert_eq!(p.year, None);
        assert_eq!(p.episode_title.as_deref(), Some("1995 The River"));
        let p = parse("Meadow [2x5] (1995) - Summer (1984).mkv");
        assert_eq!(p.year.as_deref(), Some("1995"));
        assert_eq!(p.episode_title.as_deref(), Some("Summer (1984)"));
    }

    #[test]
    fn ranges_and_stray_brackets_do_not_supply_an_episode_title() {
        for file in [
            "Meadow S02E05] - The River.mkv",
            "Meadow [S02E05) - The River.mkv",
            "Meadow S02E05 (1995] - The River.mkv",
            "Meadow [S02E05E06] - The River.mkv",
            "Meadow [02x05x06] - The River.mkv",
            "Meadow [S2E5] - E06 - The River.mkv",
            "Meadow [2x5] [1995] - 06 - The River.mkv",
            "Meadow S02E05 (1995) 1080p WEB-DL.mkv",
        ] {
            let p = parse(file);
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
            assert_eq!(p.episode_title, None, "{file}");
        }
    }

    #[test]
    fn episode_subtitles_do_not_displace_the_series_year() {
        let p = parse("Meadow (1995)/Season 01/Meadow.S01E05.1984.mkv");
        assert_eq!(p.year.as_deref(), Some("1995"));
        let p = parse("Meadow.1995.S01E05 - Summer (1984).mkv");
        assert_eq!(p.year.as_deref(), Some("1995"));
        assert_eq!(parse("Meadow.S01E05.1984.mkv").year, None);
        for file in [
            "Meadow.S2E5 - New Snow (1984).mkv",
            "02x05 - New Snow (1984).mkv",
        ] {
            let p = parse(&format!("Meadow (1995)/{file}"));
            assert_eq!(p.year.as_deref(), Some("1995"), "{file}");
            assert_eq!(
                p.episode_title.as_deref(),
                Some("New Snow (1984)"),
                "{file}"
            );
        }
        assert_eq!(
            parse("Meadow.S2E5 (1995).mkv").year.as_deref(),
            Some("1995")
        );
    }

    #[test]
    fn early_films_use_their_release_year_in_each_position() {
        for file in [
            "A Brief Scene (1897).mkv",
            "A.Brief.Scene.1897.mkv",
            "[1897] A Brief Scene.mkv",
            "1897 - A Brief Scene.mkv",
        ] {
            let p = parse(file);
            assert_eq!(
                (p.title.as_str(), p.year.as_deref()),
                ("A Brief Scene", Some("1897")),
                "{file}"
            );
        }
        assert_eq!(parse("1899 (2022).mkv").title, "1899");
    }

    #[test]
    fn specials_folder_is_season_zero() {
        let p = parse("/tv/Doctor Who/Specials/01 - The Day of the Doctor.mkv");
        assert_eq!(p.title, "Doctor Who");
        assert_eq!((p.season, p.episode), (Some(0), Some(1)));
    }

    #[test]
    fn underscore_separated_episode_codes_keep_their_show_and_numbers() {
        let root = Path::new("/tv");
        for path in [
            "/tv/Show_Name_2x05_Pilot.mkv",
            "/tv/Season 1/Show_Name_S02E05_Pilot.mkv",
            "/tv/Show_Name_Season_2_Episode_05_Pilot.mkv",
        ] {
            let p = parse_video_path(Path::new(path), Some(root));
            assert_eq!(p.title, "Show Name", "{path}");
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{path}");
        }
        for path in [
            "/tv/Show_Name_Episode_05_720p.mkv",
            "/tv/Show_Name_Ep05v2_(41858470).mkv",
            "/tv/Show Name Ep #05 [720p].mkv",
            "/tv/Show Name Ep 1900 VHSRip.mkv",
        ] {
            let p = parse(path);
            let episode = if path.contains("1900") { 1900 } else { 5 };
            assert_eq!(p.title, "Show Name", "{path}");
            assert_eq!(
                (p.year, p.season, p.episode),
                (None, None, Some(episode)),
                "{path}"
            );
        }
        assert!(!parse("/films/Star_Wars_Episode_4_A_New_Hope_1977.mkv").is_episode());
        assert!(!parse("/films/Movie_2010_1920x1080_x264_E411.mkv").is_episode());
    }

    #[test]
    fn leading_written_or_punctuated_codes_use_the_show_folder() {
        let root = Path::new("/tv");
        for file in [
            "S02, E05 - Pilot.mkv",
            "Season 2, Episode 5 - Pilot.mkv",
            "S02,_Episode_05_Pilot.mkv",
        ] {
            let path = root.join("North Valley (2019)").join(file);
            let p = parse_video_path(&path, Some(root));
            assert_eq!(p.title, "North Valley", "{file}");
            assert_eq!(p.year.as_deref(), Some("2019"), "{file}");
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
        }
    }

    #[test]
    fn explicit_codes_keep_their_show_and_season_over_a_folder_hint() {
        let root = Path::new("/tv");
        for file in [
            "North Valley S02E05E06.mkv",
            "North Valley 2x5.mkv",
            "North Valley Series 2 Ep 05.mkv",
            "North Valley S002E05.mkv",
        ] {
            let path = root.join("Season 1").join(file);
            let p = parse_video_path(&path, Some(root));
            assert_eq!(p.title, "North Valley", "{file}");
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{file}");
        }
    }

    #[test]
    fn a_digit_in_the_show_title_does_not_hide_an_explicit_episode() {
        let root = Path::new("/tv");
        for folder in ["Babylon 5 (1994)", "Babylon 5 (1994)/Season 1"] {
            for code in ["S2E5", "2x5", "02x05"] {
                let file = format!("Babylon.5.{code}.The.Long.Road.1080p.mkv");
                let path = root.join(folder).join(file);
                let p = parse_video_path(&path, Some(root));
                assert_eq!(p.title, "Babylon 5", "{path:?}");
                assert_eq!(p.year.as_deref(), Some("1994"), "{path:?}");
                assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{path:?}");
                assert_eq!(
                    p.episode_title.as_deref(),
                    Some("The Long Road"),
                    "{path:?}"
                );
            }
        }
    }

    #[test]
    fn a_matching_dated_folder_can_confirm_a_year_in_the_show_title() {
        for file in [
            "Space.1999.1x5.New.Snow.mkv",
            "Season 1/Space.1999.S1E5.New.Snow.mkv",
            "Space.1999.1975.01x05.New.Snow.mkv",
        ] {
            let p = parse(&format!("Space 1999 (1975)/{file}"));
            assert_eq!((p.season, p.episode), (Some(1), Some(5)), "{file}");
            assert_eq!(p.title, "Space 1999", "{file}");
            assert_eq!(p.year.as_deref(), Some("1975"), "{file}");
        }
        let p = parse("Space 1999 (1975)/Other.1999.S1E5.mkv");
        assert_eq!(
            (p.title.as_str(), p.year.as_deref()),
            ("Other", Some("1999"))
        );
    }

    #[test]
    fn a_matching_show_folder_resolves_ambiguous_first_season_and_specials() {
        for folder in ["Babylon 5", "Babylon 5 (1994)/Season 1"] {
            for (code, season) in [("1x6", 1), ("0X6", 0)] {
                let path = format!("/tv/{folder}/Babylon.5.{code}.The.Visit.mkv");
                let p = parse(&path);
                assert_eq!(p.title, "Babylon 5", "{path}");
                assert_eq!((p.season, p.episode), (Some(season), Some(6)), "{path}");
                assert_eq!(p.episode_title.as_deref(), Some("The Visit"), "{path}");
            }
        }
        for path in [
            "/Movies/North.Valley.5.1x6.mkv",
            "/Movies/North Valley/North.Valley.5.1x6.mkv",
            "/Movies/North Valley 5/North.Valley.5.AAC.5.1x6.mkv",
        ] {
            assert!(!parse(path).is_episode(), "{path}");
        }
    }

    #[test]
    fn audio_track_counts_after_a_decimal_do_not_turn_a_movie_into_a_show() {
        for audio in ["AAC.2.0x12", "5.1x6", "Atmos.7.1.2x3"] {
            let p = parse(&format!("/films/North.Valley.2019.{audio}.mkv"));
            assert_eq!(p.title, "North Valley", "{audio}");
            assert_eq!((p.season, p.episode), (None, None), "{audio}");
        }
        let p = parse("/tv/North.Valley.2019.2x12.mkv");
        assert_eq!((p.season, p.episode), (Some(2), Some(12)));
    }

    #[test]
    fn separators_after_a_dotted_title_do_not_leave_dots_in_the_show_name() {
        for file in [
            "North.Valley_S02E05.mkv",
            "North.Valley - S02E05.mkv",
            "North.Valley (2019).mkv",
        ] {
            assert_eq!(parse(file).title, "North Valley", "{file}");
        }
        assert_eq!(parse("Mr. Nobody (2009).mkv").title, "Mr. Nobody");
    }

    #[test]
    fn episode_codes_directly_in_a_show_folder_use_the_same_show() {
        let root = Path::new("/tv");
        for (file, season, episode) in [
            ("S02E01.mkv", Some(2), 1),
            ("2x02 - Pilot.mkv", Some(2), 2),
            ("S02E03.The.Return.mkv", Some(2), 3),
            ("Episode 4 - Home Again.mkv", None, 4),
        ] {
            let path = root.join("Show Name (2019)").join(file);
            let p = parse_video_path(&path, Some(root));
            assert_eq!(p.title, "Show Name", "{file}");
            assert_eq!(p.year.as_deref(), Some("2019"), "{file}");
            assert_eq!((p.season, p.episode), (season, Some(episode)), "{file}");
        }
        let p = parse_video_path(Path::new("/tv/S02E01.mkv"), Some(root));
        assert_eq!(p.title, "S02E01");
        let p = parse_video_path(Path::new("/tv/Folder/Own.Name.S02E01.mkv"), Some(root));
        assert_eq!(p.title, "Own Name");
    }

    #[test]
    fn a_dated_show_folder_keeps_named_and_code_only_episodes_together() {
        let root = Path::new("Television");
        let dir = root.join("North Valley (2019)");
        for (file, season, episode) in [
            ("S01E01.mkv", Some(1), 1),
            ("North.Valley.S2E5.The.Return.mkv", Some(2), 5),
            ("North_Valley_03x01.mkv", Some(3), 1),
            ("North Valley 4x2.mkv", Some(4), 2),
            ("Season 05/North.Valley.S05E01.mkv", Some(5), 1),
            ("North Valley S00E01.mkv", Some(0), 1),
            ("North Valley Episode 7.mkv", None, 7),
        ] {
            let parsed = parse_video_path(&dir.join(file), Some(root));
            assert_eq!(parsed.title, "North Valley", "{file}");
            assert_eq!(parsed.year.as_deref(), Some("2019"), "{file}");
            assert_eq!(
                (parsed.season, parsed.episode),
                (season, Some(episode)),
                "{file}"
            );
        }
    }

    #[test]
    fn a_dated_show_can_itself_be_the_library_with_or_without_season_folders() {
        for name in ["Meadow (2019)", "Meadow [2019]"] {
            let root = Path::new(name);
            for file in [
                "S01E01.mkv",
                "Meadow.S02E01.mkv",
                "Season 3/Meadow.S03E01.mkv",
                "Season 4/S04E01.mkv",
            ] {
                let parsed = parse_video_path(&root.join(file), Some(root));
                assert_eq!(parsed.title, "Meadow", "{name}/{file}");
                assert_eq!(parsed.year.as_deref(), Some("2019"), "{name}/{file}");
            }
            let other = parse_video_path(&root.join("Season 3/Other.S03E01.mkv"), Some(root));
            assert_eq!(other.title, "Other");
            assert_eq!(other.year, None);
        }
        for name in ["Television", "2024", "TV 2024"] {
            let root = Path::new(name);
            let file = parse_video_path(&root.join("S01E01.mkv"), Some(root));
            assert_eq!(file.title, "S01E01");
            assert_eq!(file.year, None);
        }
    }

    #[test]
    fn only_a_matching_episode_can_borrow_its_folders_year() {
        let root = Path::new("Television");
        let dir = root.join("Meadow (2019)");
        for (file, year) in [
            ("MEADOW.S01E01.mkv", Some("2019")),
            ("Meadow.1995.S01E01.mkv", Some("1995")),
            ("Meadow Heights.S01E01.mkv", None),
            ("Valley.S01E01.mkv", None),
            ("Meadow.mkv", None),
        ] {
            let parsed = parse_video_path(&dir.join(file), Some(root));
            assert_eq!(parsed.year.as_deref(), year, "{file}");
        }
    }

    #[test]
    fn season_folder_directly_under_library_root_keeps_filename_show() {
        let root = Path::new("/tv");
        for name in [
            "Show.Name.S01E01.mkv",
            "Show Name Episode 1.mkv",
            "Show.Name.E01.mkv",
        ] {
            let p = parse_video_path(&root.join("Season 1").join(name), Some(root));
            assert_eq!(p.title, "Show Name", "{name}");
            assert_eq!((p.season, p.episode), (Some(1), Some(1)), "{name}");
        }
        for name in ["Episode 1 - Pilot.mkv", "E01.Pilot.mkv", "01 - Pilot.mkv"] {
            let p = parse_video_path(&root.join("Season 1").join(name), Some(root));
            assert_eq!(p.title, "tv", "{name}");
            assert_eq!((p.season, p.episode), (Some(1), Some(1)), "{name}");
        }
    }

    #[test]
    fn library_root_named_after_show_supplies_title() {
        let root = Path::new("/media/Breaking Bad");
        let p = parse_video_path(
            Path::new("/media/Breaking Bad/Season 05/14 - Ozymandias.mkv"),
            Some(root),
        );
        assert_eq!(p.title, "Breaking Bad");
        assert_eq!((p.season, p.episode), (Some(5), Some(14)));
        // A file named only its season and episode names no show of its own.
        let p = parse_video_path(
            Path::new("/media/Breaking Bad/Season 05/S05E14.mkv"),
            Some(root),
        );
        assert_eq!(p.title, "Breaking Bad");
        assert_eq!((p.season, p.episode), (Some(5), Some(14)));
    }

    #[test]
    fn show_folder_year_is_used_when_filename_has_none() {
        let p = parse("/tv/Battlestar Galactica (2004)/Season 01/01 - 33.mkv");
        assert_eq!(p.title, "Battlestar Galactica");
        assert_eq!(p.year.as_deref(), Some("2004"));
        assert_eq!((p.season, p.episode), (Some(1), Some(1)));
    }

    #[test]
    fn detects_sample_and_trailer_files() {
        let root = Path::new("/media");
        assert!(is_sample_or_extra(
            Path::new("/media/movie-sample.mkv"),
            root
        ));
        assert!(is_sample_or_extra(
            Path::new("/media/Dune.2021.Trailer.mp4"),
            root
        ));
        assert!(!is_sample_or_extra(
            Path::new("/media/Dune.2021.1080p.mkv"),
            root
        ));
    }

    #[test]
    fn real_titles_are_not_mistaken_for_extras() {
        let root = Path::new("/media");
        for name in [
            "Sample.This.2012.1080p.mkv",
            "The.Trailer.Park.Boys.Movie.2006.mkv",
            "Trailer.Park.Boys.S01E01.mkv",
            "The Interview (2014).mkv",
            "The.Big.Short.2015.mkv",
            "Spider-Man.2002.mkv",
        ] {
            let path = root.join(name);
            assert!(!is_sample_or_extra(&path, root), "{name}");
        }
    }

    #[test]
    fn detects_plex_style_extras() {
        let root = Path::new("/media");
        for name in [
            "Movie (2010)-featurette.mkv",
            "Movie (2010)-behindthescenes.mkv",
            "Movie (2010) - Deleted Scene.mkv",
            "Movie (2010)-trailer2.mkv",
            "sample-group-movie.2010.mkv",
        ] {
            let path = root.join(name);
            assert!(is_sample_or_extra(&path, root), "{name}");
        }
        assert!(is_sample_or_extra(
            Path::new("/media/Movie (2010)/Featurettes/Making Of.mkv"),
            root
        ));
        assert!(is_sample_or_extra(
            Path::new("/media/Movie (2010)/Sample/abc.mkv"),
            root
        ));
    }

    #[test]
    fn library_named_extras_still_scans() {
        let root = Path::new("/media/Extras");
        assert!(!is_sample_or_extra(
            Path::new("/media/Extras/Movie.2010.mkv"),
            root
        ));
    }

    #[test]
    fn ignores_hidden_and_system_folders() {
        for name in [
            "$RECYCLE.BIN",
            ".Trash-1000",
            "@eaDir",
            "System Volume Information",
            "._Movie.mkv",
            "~snapshot",
            "Network Trash Folder",
            "Temporary Items",
            ".snapshot",
        ] {
            assert!(is_ignored_entry_name(name), "{name}");
        }
        for name in ["Movies", "Season 01", "Breaking Bad"] {
            assert!(!is_ignored_entry_name(name), "{name}");
        }
    }

    #[test]
    fn episodes_numbered_without_a_season_are_tv_with_no_season() {
        // A file names the episode's title, the show beside its year, then `Episode N`.
        let root = Path::new("/lib");
        for (n, name) in [
            (1, "Crossroads"),
            (2, "Driftwood"),
            (3, "Maria"),
            (4, "Greg"),
            (5, "Harbour"),
            (6, "Windsong"),
        ] {
            let file = format!(
                "/lib/Lanterns/{n}. {name} - Northern Lanterns (1988) Episode {n} [1080p].mkv"
            );
            let p = parse_video_path(Path::new(&file), Some(root));
            assert_eq!(p.title, "Northern Lanterns", "{file}");
            assert_eq!(p.year.as_deref(), Some("1988"), "{file}");
            assert_eq!((p.season, p.episode), (None, Some(n)), "{file}");
            assert_eq!(p.episode_title.as_deref(), Some(name), "{file}");
            assert!(p.is_episode());
        }

        let p = parse("/tv/Show Name - Episode 3 - The Title.mkv");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode),
            ("Show Name", None, Some(3))
        );
        let p = parse("/tv/Show.Name.Ep.03.720p.mkv");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode),
            ("Show Name", None, Some(3))
        );
    }

    #[test]
    fn a_file_named_only_episode_n_takes_its_show_from_its_folder() {
        let root = Path::new("/tv");
        let p = parse_video_path(Path::new("/tv/Show Name (2019)/Episode 7.mkv"), Some(root));
        assert_eq!(p.title, "Show Name");
        assert_eq!(p.year.as_deref(), Some("2019"));
        assert_eq!((p.season, p.episode), (None, Some(7)));
        assert_eq!(p.episode_title, None);
        // Directly in the library there is no show folder to name it.
        let p = parse_video_path(Path::new("/tv/Episode 7.mkv"), Some(root));
        assert_eq!((p.season, p.episode), (None, Some(7)));
    }

    #[test]
    fn season_and_episode_written_out_or_spaced() {
        for path in [
            "/tv/Show Name Season 01 Episode 02.mkv",
            "/tv/Show Name Season 01, Episode 02.mkv",
            "/tv/Show Name Season 1 Episode 2.mkv",
            "/tv/Show Name - Season 1, Episode 2 - Title.mkv",
            "/tv/Show.Name.Season.01.Episode.02.720p.mkv",
            "/tv/Show Name Season 1 Ep 2.mkv",
            "/tv/Show Name S01 Episode 02.mkv",
            "/tv/Show Name S01, E02.mkv",
            "/tv/Show Name S01 E02.mkv",
            "/tv/Show Name S1, E2.mkv",
            "/tv/Show Name S1 E2.mkv",
            "/tv/Show.Name.S01.E02.720p.mkv",
            "/tv/Show Name S01E02.mkv",
        ] {
            let p = parse(path);
            assert_eq!(p.title, "Show Name", "{path}");
            assert_eq!((p.season, p.episode), (Some(1), Some(2)), "{path}");
            assert_eq!(
                explicit_season_episode(path),
                Some((1, 2)),
                "{path} is read by the explicit reader alone"
            );
        }
        let p = parse("/tv/Show Name (2019) S1, E2 - Pilot.mkv");
        assert_eq!(p.title, "Show Name");
        assert_eq!(p.year.as_deref(), Some("2019"));
        assert_eq!((p.season, p.episode), (Some(1), Some(2)));
    }

    #[test]
    fn air_dates_and_resolution_tags_do_not_turn_numbered_episodes_into_films() {
        for file in [
            "Morning Show Episode 3 1920 x 1080.mkv",
            "Morning Show Ep 03 [1920 x 808].mp4",
            "Morning Show Episode 3 2023-10-30.mkv",
            "Morning Show Episode 3 30.10.2023.mkv",
        ] {
            let p = parse(file);
            assert_eq!((p.season, p.episode), (None, Some(3)), "{file}");
            assert_eq!(p.title, "Morning Show", "{file}");
            assert_eq!(p.year, None, "{file}");
        }
        let film = parse("The Voyage Episode 3 (1995) 1920 x 1080.mkv");
        assert!(!film.is_episode());
        assert_eq!(film.title, "The Voyage Episode 3");
        assert_eq!(film.year.as_deref(), Some("1995"));
    }

    #[test]
    fn numbered_films_keep_the_episode_number_and_subtitle_in_movie_searches() {
        for (file, expected) in [
            (
                "Star Wars Episode 4 - A New Hope (1977).mkv",
                "Star Wars Episode 4 - A New Hope",
            ),
            (
                "Star.Wars.Episode.4.A.New.Hope.1977.1080p.mkv",
                "Star Wars Episode 4 A New Hope",
            ),
            (
                "Star_Wars_Episode_4_A_New_Hope_1977.mkv",
                "Star Wars Episode 4 A New Hope",
            ),
        ] {
            let p = parse(file);
            assert_eq!(p.title, expected, "{file}");
            assert_eq!(p.year.as_deref(), Some("1977"), "{file}");
            assert!(!p.is_episode(), "{file}");
        }
        let p = parse("North Valley (2019) Episode 4 - A New Hope.mkv");
        assert_eq!(p.title, "North Valley");
        assert_eq!(p.episode, Some(4));
    }

    #[test]
    fn movies_with_episode_like_words_stay_movies() {
        // A year after `Episode N` makes it part of a movie's title.
        let p = parse("/movies/Star Wars Episode 4 - A New Hope (1977).mkv");
        assert!(!p.is_episode());
        assert_eq!(p.year.as_deref(), Some("1977"));
        // The release tag `E411` reads as an episode number, and a lone episode is no episode.
        let p = parse("/movies/Masters.of.Menace.1990.DVDRip.x264-E411-CG.mkv");
        assert_eq!(p.title, "Masters of Menace");
        assert_eq!((p.season, p.episode), (None, None));
        let p = parse("/movies/Pines of the North 1-5 Collection/Pines of the North 3.mkv");
        assert!(!p.is_episode());
    }

    #[test]
    fn release_tags_after_the_title_are_dropped() {
        let p = parse("/movies/Future Shock - CRB - CG.avi");
        assert_eq!(p.title, "Future Shock");
        assert!(!p.is_episode());
        // Words that are part of the title stay.
        assert_eq!(
            without_release_tags("Batman - The Movie"),
            "Batman - The Movie"
        );
        assert_eq!(
            without_release_tags("Alien - Director's Cut"),
            "Alien - Director's Cut"
        );
        assert_eq!(without_release_tags("CG"), "CG");
        assert_eq!(
            without_release_tags("Blade Runner - 2049"),
            "Blade Runner - 2049"
        );
    }

    #[test]
    fn a_film_released_again_and_a_tag_in_brackets_give_the_films_title() {
        // From a real library: the 2019 film back in 2026 as an Encore, in a release folder.
        let root = Path::new("/downloads");
        let p = parse_video_path(
            Path::new(concat!(
                "/downloads/Avengers.Endgame.Encore.2026.1080p.IMAX.DSNP.WEB-DL.DDP5.1.Atmos.H264",
                ".MP4-BTM/Avengers.Endgame.Encore.2026.1080p.IMAX.DSNP.WEB-DL[Ben The Men].mp4"
            )),
            Some(root),
        );
        assert_eq!(
            (p.title.as_str(), p.year.as_deref()),
            ("Avengers Endgame", None)
        );
        assert!(!p.is_episode());
        let p = parse_video_path(
            Path::new("/downloads/The Devil's Rain (CG).avi"),
            Some(root),
        );
        assert_eq!(
            (p.title.as_str(), p.year.as_deref()),
            ("The Devil's Rain", None)
        );
        assert!(!p.is_episode());
    }

    #[test]
    fn titles_lose_a_separator_left_on_their_end() {
        let p = parse("/movies/The Visitor.1979.DVDRIP.x264.Brillo17(CG).mkv");
        assert_eq!(p.title, "The Visitor");
        assert_eq!(p.year.as_deref(), Some("1979"));
        let p = parse("/movies/Revisiting the Visitor.2009.DVDRIP.XVID.Brillo17(CG).avi");
        assert_eq!(p.title, "Revisiting the Visitor");
    }

    #[test]
    fn a_show_folder_with_a_range_of_years_gives_the_first() {
        let p = parse("/tv/Show Name (2010-2012)/Season 01/01 - Pilot.mkv");
        assert_eq!(p.title, "Show Name");
        assert_eq!(p.year.as_deref(), Some("2010"));
        assert_eq!((p.season, p.episode), (Some(1), Some(1)));
    }

    #[test]
    fn a_four_digit_show_title_before_an_episode_marker_is_not_a_year_prefix() {
        for file in [
            "1923 - S01E02.mkv",
            "1923 - 1x02 - Pilot.mkv",
            "1923 - Season 1 Episode 2.mkv",
        ] {
            let p = parse(file);
            assert_eq!((p.title.as_str(), p.year), ("1923", None), "{file}");
            assert_eq!((p.season, p.episode), (Some(1), Some(2)), "{file}");
        }
        let p = parse("1995 - Meadow S01E02.mkv");
        assert_eq!(
            (p.title.as_str(), p.year.as_deref()),
            ("Meadow", Some("1995"))
        );
    }

    #[test]
    fn a_number_sign_in_an_episode_code_keeps_the_explicit_season() {
        let root = Path::new("library");
        for file in [
            "Meadow Season 2 Episode #05.mkv",
            "Meadow S02 Ep #5.mkv",
            "Meadow S02E#5.mkv",
        ] {
            let p = parse_video_path(&root.join("Season 1").join(file), Some(root));
            assert_eq!(
                (p.title.as_str(), p.season, p.episode),
                ("Meadow", Some(2), Some(5)),
                "{file}"
            );
        }
        let p = parse("Meadow/Season 2 Episode #05 - Pilot.mkv");
        assert_eq!(p.title, "Meadow");
        let p = parse("Meadow/Season 2 Episode 1005.mkv");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode),
            ("Meadow", Some(2), Some(1005))
        );
    }

    #[test]
    fn provider_identifiers_cannot_change_a_title_year_or_episode_type() {
        for file in [
            "Meadow {tmdb-1999}.mkv",
            "Meadow {imdb-tt1234567}.mkv",
            "Meadow [tmdb-1999].mkv",
        ] {
            let p = parse(file);
            assert_eq!((p.title.as_str(), p.year), ("Meadow", None), "{file}");
        }
        for file in [
            "Meadow {tvdb-1999}/Season 1/02.mkv",
            "Meadow Episode 2 [tvdb-1999].mkv",
            "Meadow {tvdb-123456} S01E02.mkv",
        ] {
            let p = parse(file);
            assert_eq!(
                (p.title.as_str(), p.year, p.episode),
                ("Meadow", None, Some(2)),
                "{file}"
            );
        }
    }

    #[test]
    fn a_year_in_a_numbered_subtitle_cannot_replace_the_show_folder_year() {
        for file in [
            "01 - Summer 1984.mkv",
            "E01 - Summer 1984.mkv",
            "Episode 1 - Summer 1984.mkv",
        ] {
            let p = parse(&format!("Meadow (1995)/Season 1/{file}"));
            assert_eq!(
                (p.title.as_str(), p.year.as_deref(), p.episode),
                ("Meadow", Some("1995"), Some(1)),
                "{file}"
            );
        }
        let p = parse("Meadow (1995)/Season 1/Meadow (2010) S01E01.mkv");
        assert_eq!(p.year.as_deref(), Some("2010"));
    }

    #[test]
    fn written_seasons_override_a_conflicting_folder() {
        for marker in [
            "Season 2.05",
            "Series 2, 05",
            "Season 002 Episode 05",
            "S02 Ep. 05",
        ] {
            let p = parse(&format!("Meadow/Season 1/Meadow {marker}.mkv"));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{marker}");
            assert_eq!(
                parse(&format!("Meadow {marker}.mkv")).title,
                "Meadow",
                "{marker}"
            );
        }
    }

    #[test]
    fn english_episode_labels_keep_the_folder_year() {
        for marker in ["Episode #05", "Ep. 05", "Episode_05", "E05"] {
            let p = parse(&format!(
                "Meadow (1995)/Season 2/{marker} - Summer 1984.mkv"
            ));
            assert_eq!((p.season, p.episode), (Some(2), Some(5)), "{marker}");
            assert_eq!(p.year.as_deref(), Some("1995"));
        }
    }

    #[test]
    fn numbered_subtitles_do_not_supply_a_missing_series_year() {
        for file in ["01 - Summer 1984", "02 - 2001", "03 - The Year 2020"] {
            let p = parse(&format!("Meadow/Season 1/{file}.mkv"));
            assert_eq!(p.year, None, "{file}");
        }
    }
}
