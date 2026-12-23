//! What the Scan popup says: what a chosen folder holds before it is added, how its scan
//! is going, and what the scan found. Each stage is a list of lines (what is counted, and how
//! many) with a few words under them; `add_library` shows them.

use crate::Core::{
    merge::MergeSummary,
    models::{AppConfig, LibraryStats, format_file_size},
    scanner::{LibrarySurvey, ScanResult, shown_key},
};
use std::borrow::Cow;
use std::collections::BinaryHeap;
use std::time::Duration;

/// One line of the popup: what is counted (`label`), and how many (`value`); or, under such a
/// line, one of what it counts (`item`: a folder that could not be read), with no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub label: String,
    pub value: String,
    pub item: bool,
}

fn line(label: &str, value: impl Into<String>) -> Detail {
    Detail {
        label: label.to_string(),
        value: value.into(),
        item: false,
    }
}

/// The most paths that could not be read the popup names, one per line; the rest are counted
/// on a line of their own.
const NAMED_FOLDERS: usize = 200;

fn display_key(key: &str) -> Cow<'_, str> {
    if std::path::MAIN_SEPARATOR == '/' || !key.contains('/') {
        Cow::Borrowed(key)
    } else {
        Cow::Owned(shown_key(key))
    }
}

// Compare the displayed path, using its original spelling to break ties.
type RankedName<'a> = (String, Cow<'a, str>);

// Return the discarded key so the next ASCII path can reuse its storage.
fn keep_name<'a>(
    first: &mut BinaryHeap<RankedName<'a>>,
    limit: usize,
    mut entry: RankedName<'a>,
) -> String {
    if first.len() < limit {
        first.push(entry);
        return String::new();
    }
    if let Some(mut last) = first.peek_mut()
        && entry < *last
    {
        std::mem::swap(&mut entry, &mut *last);
    }
    entry.0
}

fn collect_names<'a>(
    first: &mut BinaryHeap<RankedName<'a>>,
    folders: &'a [String],
    limit: usize,
    cutoff: Option<&RankedName<'a>>,
    display: &impl Fn(&'a str) -> Cow<'a, str>,
) {
    let mut key = String::new();
    for folder in folders {
        let name = display(folder);
        if name.is_ascii() {
            key.clear();
            key.push_str(&name);
            key.make_ascii_lowercase();
        } else {
            key = name.to_lowercase();
        }
        let entry = (key, name);
        // There are already enough names from earlier windows to exclude
        // anything at or after this exact spelling, even across duplicates.
        key = if cutoff.is_some_and(|last| entry >= *last) {
            entry.0
        } else {
            keep_name(first, limit, entry)
        };
    }
}

/// A disconnected drive can leave thousands of unreadable paths. A name
/// outside the first few of its own range cannot be in the final preview.
/// Reduce on the workers, then combine only their candidates on the UI.
fn first_names<'a>(
    folders: &'a [String],
    limit: usize,
    display: impl Fn(&'a str) -> Cow<'a, str> + Sync,
) -> Vec<String> {
    let limit = limit.min(folders.len());
    if limit == 0 {
        return Vec::new();
    }
    let mut first = BinaryHeap::with_capacity(limit);
    // map_ranges makes up to four pieces per participant. Keep at most
    // half a window of candidates, even when the last paths all sort first.
    let grain = limit.saturating_mul(8).max(256);
    for window in folders.chunks(crate::Core::parallel::ROW_BATCH) {
        let width = window.len() / grain;
        if width < 2 || crate::Core::resources::local_limit() == 1 {
            collect_names(&mut first, window, limit, None, &display);
            continue;
        }
        let cutoff = first.peek().filter(|_| first.len() == limit);
        let parts = crate::Core::parallel::map_ranges(window.len(), width, |range| {
            let mut names = BinaryHeap::new();
            collect_names(&mut names, &window[range], limit, cutoff, &display);
            names
        });
        for entry in parts.into_iter().flatten() {
            keep_name(&mut first, limit, entry);
        }
    }
    first
        .into_sorted_vec()
        .into_iter()
        .map(|(_, name)| name.into_owned())
        .collect()
}

/// "Paths that could not be read", how many, and under it each of them by name.
fn unreadable_lines<'a>(
    details: &mut Vec<Detail>,
    folders: &'a [String],
    display: impl Fn(&'a str) -> Cow<'a, str> + Sync,
) {
    if folders.is_empty() {
        return;
    }
    details.push(line("Paths that could not be read", count(folders.len())));
    let names = first_names(folders, NAMED_FOLDERS, display);
    details.extend(names.into_iter().map(|label| Detail {
        label,
        value: String::new(),
        item: true,
    }));
    if folders.len() > NAMED_FOLDERS {
        details.push(Detail {
            label: format!("and {} more", count(folders.len() - NAMED_FOLDERS)),
            value: String::new(),
            item: true,
        });
    }
}

/// The services a scan can look videos up on: those Settings has a key or token for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Services {
    pub tmdb: bool,
    pub tvdb: bool,
    pub omdb: bool,
}

impl Services {
    pub fn of(config: &AppConfig) -> Self {
        Self {
            tmdb: !config.tmdb_read_access_token.trim().is_empty(),
            tvdb: !config.tvdb_api_key.trim().is_empty(),
            omdb: !config.omdb_api_key.trim().is_empty(),
        }
    }

    fn any(self) -> bool {
        self.tmdb || self.tvdb || self.omdb
    }

    /// The configured services in display order.
    fn names(self) -> String {
        [
            (self.tmdb, "TMDB"),
            (self.tvdb, "TVDb"),
            (self.omdb, "OMDb"),
        ]
        .iter()
        .filter(|(set, _)| *set)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// A count with its thousands parted by commas: "80,000".
pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A time taken, to the second: "0:42", "12:05", "1:02:03".
pub fn elapsed(time: Duration) -> String {
    let secs = time.as_secs();
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// "1 show" or "12 shows", and the like.
fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

/// The lines for a folder looked through, before it is added, and what the popup says under
/// them (what Scan will do).
pub fn survey_details(
    survey: &LibrarySurvey,
    in_sidebar: bool,
    services: Services,
) -> (Vec<Detail>, String) {
    let movies = survey.video_files - survey.episodes;
    let mut details = vec![
        line("Video files", count(survey.video_files)),
        line("Folders holding them", count(survey.folders)),
        line("Total size", format_file_size(survey.total_bytes)),
        line("Movies, by their file names", count(movies)),
        line(
            "TV episodes, by their file names",
            if survey.episodes == 0 {
                "0".to_string()
            } else {
                format!(
                    "{} of {}",
                    count(survey.episodes),
                    counted(survey.shows, "show", "shows")
                )
            },
        ),
    ];
    if survey.extras_skipped > 0 {
        details.push(line(
            "Samples and trailers passed over",
            count(survey.extras_skipped),
        ));
    }
    if survey.skipped_names > 0 {
        details.push(line(
            "Files passed over (names not UTF-8)",
            count(survey.skipped_names),
        ));
    }
    let movie_services = Services {
        tvdb: false,
        ..services
    };
    let provider_names = |available: Services| {
        if available.any() {
            available.names()
        } else {
            "File names only".to_string()
        }
    };
    if movies > 0 {
        details.push(line(
            "Movie lookup services",
            provider_names(movie_services),
        ));
    }
    if survey.episodes > 0 {
        details.push(line("TV lookup services", provider_names(services)));
    }
    if in_sidebar {
        details.push(line("Already in the sidebar", "Yes"));
    }
    // Last, as the list of them can be long.
    unreadable_lines(&mut details, &survey.unreadable_folders, Cow::Borrowed);

    let note = if survey.video_files == 0 {
        let found = if survey.unreadable_folders.is_empty() && survey.skipped_names == 0 {
            "No video files were found in this folder."
        } else {
            "No video files were found in the paths KinoChest could check."
        };
        if in_sidebar {
            format!(
                "{found} Scan checks this library again. Make sure your drives are connected \
                 before confirming any missing files."
            )
        } else {
            format!("{found} Scan adds the folder to the sidebar. Use Rescan after adding videos.")
        }
    } else if !movie_services.any() && (survey.episodes == 0 || !services.any()) {
        "Scan catalogues these videos using their file names. To look up movies, add a TMDB or \
         OMDb credential in Settings. For TV episodes, TVDb is also supported."
            .to_string()
    } else {
        let mut note = if in_sidebar {
            "Scan checks the library again and keeps existing catalogue entries for the videos it finds."
        } else {
            "Scan adds the folder to the sidebar and catalogues the videos it finds."
        }
        .to_string();
        if movies > 0 && !movie_services.any() {
            note.push_str(" Movies use their file names until a TMDB or OMDb credential is added.");
        }
        note
    };
    (details, note)
}

/// The lines while the scan looks through the folder (`total` 0: it is still finding the files,
/// `checked` of them so far), or checks the files it found.
pub fn scan_progress_details(
    checked: usize,
    total: usize,
    looked_up: usize,
    time: Duration,
) -> Vec<Detail> {
    if total == 0 {
        return vec![
            line("Video files found", count(checked)),
            line("Elapsed", elapsed(time)),
        ];
    }
    vec![
        line(
            "Files checked",
            format!("{} of {}", count(checked), count(total)),
        ),
        line("Completed online lookups", count(looked_up)),
        line("Elapsed", elapsed(time)),
    ]
}

/// The lines once the scan has ended: what the library holds now (`stats`, `videos` in all),
/// what this scan did, how long it took, and the paths it could not read.
pub fn scan_result_details(
    videos: usize,
    stats: &LibraryStats,
    result: &ScanResult,
    summary: &MergeSummary,
    took: Duration,
) -> Vec<Detail> {
    let mut details = vec![
        line("Videos in the library", count(videos)),
        line("Movies", count(stats.movie_count)),
        line(
            "TV shows",
            format!(
                "{} ({})",
                count(stats.series_count),
                counted(stats.episode_count, "episode", "episodes")
            ),
        ),
        line("Identified", count(videos - stats.unmatched_count)),
        line("Not identified", count(stats.unmatched_count)),
        line("New in this scan", count(summary.added)),
        line("Completed online lookups", count(result.fetched_count)),
    ];
    if result.cached_count > 0 {
        details.push(line("Already catalogued", count(result.cached_count)));
    }
    if summary.moved > 0 {
        details.push(line("Moved", count(summary.moved)));
    }
    if summary.pruned > 0 {
        details.push(line("Removed (files gone)", count(summary.pruned)));
    }
    details.push(line("Total size", stats.total_size().label()));
    details.push(line("Took", elapsed(took)));
    unreadable_lines(&mut details, &result.unreadable_dirs, display_key);
    details
}

/// The most paths that could not be read a message names; the rest are counted.
const FOLDERS_IN_A_MESSAGE: usize = 5;

/// What a finished scan says of the paths it could not read (its `unreadable_dirs`): that
/// what is catalogued in them was kept, and, unless the popup lists them (`listed`), which they
/// are, for the message that tells how a scan without the popup ended.
pub fn unreadable_note(unreadable_dirs: &[String], listed: bool) -> String {
    let one = unreadable_dirs.len() == 1;
    if listed {
        return if one {
            "The catalogue entries for the unreadable path were kept.".to_string()
        } else {
            "The catalogue entries for the unreadable paths were kept.".to_string()
        };
    }
    let mut names = first_names(unreadable_dirs, FOLDERS_IN_A_MESSAGE, display_key);
    if unreadable_dirs.len() > FOLDERS_IN_A_MESSAGE {
        names.push(format!(
            "and {} more",
            count(unreadable_dirs.len() - FOLDERS_IN_A_MESSAGE)
        ));
    }
    let names = names.join(", ");
    if one {
        format!("KinoChest could not read {names}. The affected catalogue entries were kept.")
    } else {
        format!(
            "KinoChest could not read {} paths ({names}). The affected catalogue entries were kept.",
            count(unreadable_dirs.len())
        )
    }
}

/// What the popup says under the scan's lines: that it was cancelled, anything to know (a
/// service's trouble, files left for the next scan, a missing key), or that all went well.
pub fn scan_result_note(cancelled: bool, problems: &[String], videos: usize) -> String {
    let mut sentences = Vec::new();
    if cancelled {
        sentences.push(
            "The scan was cancelled: what it had found is kept, and nothing was removed."
                .to_string(),
        );
    }
    sentences.extend(problems.iter().cloned());
    if sentences.is_empty() && videos == 0 {
        "No video files were found in this library.".to_string()
    } else if sentences.is_empty() {
        "Every video was catalogued. Open Movies or Television in the sidebar and pick a genre to \
         see them."
            .to_string()
    } else {
        sentences.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::parallel;

    fn labels(details: &[Detail]) -> Vec<&str> {
        details.iter().map(|detail| detail.label.as_str()).collect()
    }

    fn value<'a>(details: &'a [Detail], label: &str) -> &'a str {
        details
            .iter()
            .find(|detail| detail.label == label)
            .map(|detail| detail.value.as_str())
            .unwrap_or_else(|| panic!("no {label} in {details:?}"))
    }

    /// The lines naming one of what the line above them counts.
    fn items(details: &[Detail]) -> Vec<&str> {
        details
            .iter()
            .filter(|detail| detail.item)
            .map(|detail| {
                assert!(detail.value.is_empty(), "{detail:?}");
                detail.label.as_str()
            })
            .collect()
    }

    #[test]
    fn counts_and_times_read_as_people_write_them() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000), "1,000");
        assert_eq!(count(80_000), "80,000");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(elapsed(Duration::from_secs(0)), "0:00");
        assert_eq!(elapsed(Duration::from_secs(42)), "0:42");
        assert_eq!(elapsed(Duration::from_secs(725)), "12:05");
        assert_eq!(elapsed(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn a_folder_looked_through_shows_what_it_holds_and_what_scan_will_do() {
        let survey = LibrarySurvey {
            video_files: 1_250,
            folders: 40,
            total_bytes: 3 * 1024 * 1024 * 1024,
            episodes: 250,
            shows: 1,
            extras_skipped: 12,
            ..LibrarySurvey::default()
        };
        let all = Services {
            tmdb: true,
            tvdb: true,
            omdb: true,
        };
        let (details, note) = survey_details(&survey, false, all);
        assert_eq!(
            labels(&details),
            vec![
                "Video files",
                "Folders holding them",
                "Total size",
                "Movies, by their file names",
                "TV episodes, by their file names",
                "Samples and trailers passed over",
                "Movie lookup services",
                "TV lookup services",
            ]
        );
        assert_eq!(value(&details, "Video files"), "1,250");
        assert_eq!(value(&details, "Total size"), "3.00 GB");
        assert_eq!(value(&details, "Movies, by their file names"), "1,000");
        assert_eq!(
            value(&details, "TV episodes, by their file names"),
            "250 of 1 show"
        );
        assert_eq!(value(&details, "Movie lookup services"), "TMDB, OMDb");
        assert_eq!(value(&details, "TV lookup services"), "TMDB, TVDb, OMDb");
        assert!(note.starts_with("Scan adds the folder"), "{note}");

        // No keys: the titles come from the file names, and the note says how to fetch them.
        let (details, note) = survey_details(&survey, false, Services::default());
        assert_eq!(value(&details, "Movie lookup services"), "File names only");
        assert!(note.contains("add a TMDB or"), "{note}");

        assert!(items(&details).is_empty());

        // Already a library, with folders that could not be read and a name that is not UTF-8:
        // the folders are counted and named, one per line in alphabetical order (whatever the
        // case), after everything else.
        let troubled = LibrarySurvey {
            unreadable_folders: vec![
                "TV/Old Shows".to_string(),
                "private".to_string(),
                "Movies/Locked".to_string(),
            ],
            skipped_names: 1,
            ..survey.clone()
        };
        let only_omdb = Services {
            omdb: true,
            ..Services::default()
        };
        let (details, note) = survey_details(&troubled, true, only_omdb);
        assert_eq!(value(&details, "Files passed over (names not UTF-8)"), "1");
        assert_eq!(value(&details, "TV lookup services"), "OMDb");
        assert_eq!(value(&details, "Already in the sidebar"), "Yes");
        assert_eq!(
            labels(&details)[details.len() - 5..],
            [
                "Already in the sidebar",
                "Paths that could not be read",
                "Movies/Locked",
                "private",
                "TV/Old Shows"
            ]
        );
        assert_eq!(value(&details, "Paths that could not be read"), "3");
        assert_eq!(
            items(&details),
            vec!["Movies/Locked", "private", "TV/Old Shows"]
        );
        assert!(note.starts_with("Scan checks the library again"), "{note}");

        // However many there are, the popup names a few hundred, and counts the rest.
        let many: Vec<String> = (1..=NAMED_FOLDERS + 3)
            .rev()
            .map(|n| format!("Locked {n:03}"))
            .collect();
        let locked = LibrarySurvey {
            unreadable_folders: many,
            ..survey.clone()
        };
        let (details, _) = survey_details(&locked, false, all);
        assert_eq!(value(&details, "Paths that could not be read"), "203");
        let named = items(&details);
        assert_eq!(named.len(), NAMED_FOLDERS + 1);
        assert_eq!(named[0], "Locked 001");
        assert_eq!(named[NAMED_FOLDERS - 1], "Locked 200");
        assert_eq!(named[NAMED_FOLDERS], "and 3 more");

        // An empty folder.
        let (details, note) = survey_details(&LibrarySurvey::default(), false, all);
        assert_eq!(value(&details, "Video files"), "0");
        assert_eq!(value(&details, "TV episodes, by their file names"), "0");
        assert!(note.starts_with("No video files were found"), "{note}");
    }

    #[test]
    fn an_empty_resurvey_does_not_offer_to_add_the_same_library_again() {
        let mut survey = LibrarySurvey::default();
        for incomplete in [false, true] {
            if incomplete {
                survey.unreadable_folders.push("Unavailable".into());
            }
            let (_, rescan) = survey_details(&survey, true, Services::default());
            assert!(rescan.contains("checks this library again"), "{rescan}");
            assert!(!rescan.contains("Scan adds"), "{rescan}");
            let (_, add) = survey_details(&survey, false, Services::default());
            assert!(add.contains("Scan adds"), "{add}");
            for note in [rescan, add] {
                assert_eq!(note.contains("paths KinoChest could check"), incomplete);
            }
        }
    }

    #[test]
    fn a_scan_shows_how_far_it_is_then_what_it_found() {
        let walking = scan_progress_details(1_250, 0, 0, Duration::from_secs(3));
        assert_eq!(labels(&walking), vec!["Video files found", "Elapsed"]);
        assert_eq!(value(&walking, "Video files found"), "1,250");
        let checking = scan_progress_details(512, 1_250, 40, Duration::from_secs(65));
        assert_eq!(value(&checking, "Files checked"), "512 of 1,250");
        assert_eq!(value(&checking, "Completed online lookups"), "40");
        assert_eq!(value(&checking, "Elapsed"), "1:05");

        let stats = LibraryStats {
            movie_count: 1_000,
            series_count: 1,
            episode_count: 250,
            unmatched_count: 50,
            missing_rating_count: 0,
            movies_size: crate::Core::models::MediaSize {
                bytes: 768,
                incomplete: false,
            },
            television_size: crate::Core::models::MediaSize {
                bytes: 256,
                incomplete: false,
            },
        };
        let result = ScanResult {
            fetched_count: 1_200,
            ..ScanResult::default()
        };
        let summary = MergeSummary {
            added: 1_250,
            ..MergeSummary::default()
        };
        let found = scan_result_details(1_250, &stats, &result, &summary, Duration::from_secs(90));
        assert_eq!(
            labels(&found),
            vec![
                "Videos in the library",
                "Movies",
                "TV shows",
                "Identified",
                "Not identified",
                "New in this scan",
                "Completed online lookups",
                "Total size",
                "Took",
            ]
        );
        assert_eq!(value(&found, "TV shows"), "1 (250 episodes)");
        assert_eq!(value(&found, "Identified"), "1,200");
        assert_eq!(value(&found, "Took"), "1:30");
        assert!(items(&found).is_empty());

        // A library scanned before: what was kept, moved, and removed, and the folders that
        // could not be read, named last, in alphabetical order, as the system writes paths.
        let mut again = ScanResult {
            cached_count: 1_240,
            ..ScanResult::default()
        };
        again.unreadable_dirs.push("TV/Old Shows".into());
        again.unreadable_dirs.push("Private".into());
        let changes = MergeSummary {
            moved: 3,
            pruned: 2,
            ..MergeSummary::default()
        };
        let found = scan_result_details(1_248, &stats, &again, &changes, Duration::ZERO);
        assert_eq!(value(&found, "Already catalogued"), "1,240");
        assert_eq!(value(&found, "Moved"), "3");
        assert_eq!(value(&found, "Removed (files gone)"), "2");
        let old_shows = format!("TV{}Old Shows", std::path::MAIN_SEPARATOR);
        assert_eq!(
            labels(&found)[found.len() - 4..],
            [
                "Took",
                "Paths that could not be read",
                "Private",
                old_shows.as_str()
            ]
        );
        assert_eq!(value(&found, "Paths that could not be read"), "2");
        assert_eq!(items(&found), vec!["Private", old_shows.as_str()]);
    }

    #[test]
    fn unreadable_previews_match_a_full_sort_across_windows() {
        let _activity = crate::Core::resources::activity();
        let mut folders: Vec<_> = (0..2 * parallel::ROW_BATCH)
            .rev()
            .map(|n| format!("Zed/{n:05}"))
            .collect();
        folders[0] = "a/İ".into();
        folders[parallel::ROW_BATCH] = "A/İ".into();
        folders.extend(["a/İ", "a0", "a/i\u{307}", "A/i\u{307}", "a/é"].map(String::from));

        // Survey paths are already displayed. Scan keys use the native
        // separator before sorting, which can change where "a0" belongs.
        let mut survey = folders.clone();
        let mut scan: Vec<_> = folders.iter().map(|key| shown_key(key)).collect();
        for names in [&mut survey, &mut scan] {
            names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
        }
        let mut details = Vec::new();
        unreadable_lines(&mut details, &folders, Cow::Borrowed);
        assert_eq!(items(&details)[..NAMED_FOLDERS], survey[..NAMED_FOLDERS]);
        details.clear();
        unreadable_lines(&mut details, &folders, display_key);
        let visible = items(&details);
        assert_eq!(visible[..NAMED_FOLDERS], scan[..NAMED_FOLDERS]);
        assert_eq!(
            visible[NAMED_FOLDERS],
            format!("and {} more", count(folders.len() - NAMED_FOLDERS))
        );
        let expected = format!(
            "({}, and {} more)",
            scan[..FOLDERS_IN_A_MESSAGE].join(", "),
            count(folders.len() - FOLDERS_IN_A_MESSAGE)
        );
        assert!(unreadable_note(&folders, false).contains(&expected));
    }

    #[test]
    fn later_unreadable_ranges_discard_only_names_outside_the_filled_preview() {
        let cutoff = ("tv/locked".to_string(), Cow::Borrowed("tv/locked"));
        let later = ["tv/locked", "Zed", "TV/Season 1"].map(String::from);
        let mut names = BinaryHeap::new();
        collect_names(&mut names, &later, 3, Some(&cutoff), &Cow::Borrowed);
        assert!(names.is_empty());
        let tied = ["tv/Locked", "TV/LOCKED", "TV/LOCKED", "TV/Locked"].map(String::from);
        collect_names(&mut names, &tied, 3, Some(&cutoff), &Cow::Borrowed);
        let kept: Vec<_> = names
            .into_sorted_vec()
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(kept, ["TV/LOCKED", "TV/LOCKED", "TV/Locked"]);
    }

    #[test]
    fn unreadable_ranges_rank_the_displayed_names_once_even_with_a_short_tail() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _activity = crate::Core::resources::activity();
        let n = parallel::ROW_BATCH;
        let mut paths = vec!["Folder/locked".to_string(); 2 * n + 7];
        for i in (n..paths.len()).step_by(13) {
            paths[i] = format!("Folder/{:05}", paths.len() - i);
        }
        paths[2 * n..].clone_from_slice(
            &["A/Σ", "A/σ", "A/İ", "A0", "A/i\u{307}", "A/ΟΣ", "A/Ος"].map(String::from),
        );
        let mut expected: Vec<_> = paths.iter().map(|s| s.replace('/', "\\")).collect();
        expected.sort_by_cached_key(|s| (s.to_lowercase(), s.clone()));
        assert!(first_names(&paths, 0, |_| panic!("empty preview")).is_empty());
        for limit in [1, FOLDERS_IN_A_MESSAGE, NAMED_FOLDERS] {
            let visits = AtomicUsize::new(0);
            let names = first_names(&paths, limit, |s| {
                visits.fetch_add(1, Ordering::Relaxed);
                Cow::Owned(s.replace('/', "\\"))
            });
            assert_eq!(visits.into_inner(), paths.len());
            assert_eq!(names, expected[..limit]);
        }
    }

    #[test]
    fn a_message_names_the_folders_a_scan_could_not_read() {
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            unreadable_note(&["TV/Old Shows".to_string()], false),
            format!(
                "KinoChest could not read TV{sep}Old Shows. The affected catalogue entries were kept."
            )
        );
        // In alphabetical order, whatever the case.
        let three = ["TV/Old Shows", "private", "Movies/Locked"].map(String::from);
        assert_eq!(
            unreadable_note(&three, false),
            format!(
                "KinoChest could not read 3 paths (Movies{sep}Locked, private, TV{sep}Old Shows). The affected catalogue entries were kept."
            )
        );
        // A few by name, and the rest counted.
        let many: Vec<String> = (1..=8).rev().map(|n| format!("Locked {n}")).collect();
        let note = unreadable_note(&many, false);
        assert!(
            note.starts_with("KinoChest could not read 8 paths"),
            "{note}"
        );
        assert!(
            note.ends_with(
                "(Locked 1, Locked 2, Locked 3, Locked 4, Locked 5, and 3 more). The affected catalogue entries were kept."
            ),
            "{note}"
        );
        // The popup lists them in its lines: its note only says what was kept.
        assert_eq!(
            unreadable_note(&three, true),
            "The catalogue entries for the unreadable paths were kept."
        );
        assert_eq!(
            unreadable_note(&three[..1], true),
            "The catalogue entries for the unreadable path were kept."
        );
    }

    #[test]
    fn the_note_under_a_scans_result_says_what_to_know() {
        assert!(scan_result_note(false, &[], 0).starts_with("No video files"));
        assert!(scan_result_note(true, &[], 0).starts_with("The scan was cancelled"));
        assert!(scan_result_note(false, &[], 1).starts_with("Every video was catalogued"));
        let problems = vec!["TMDB refused the token.".to_string()];
        assert_eq!(
            scan_result_note(false, &problems, 0),
            "TMDB refused the token."
        );
        let note = scan_result_note(true, &problems, 0);
        assert!(note.starts_with("The scan was cancelled"), "{note}");
        assert!(note.ends_with("TMDB refused the token."), "{note}");
    }
}
