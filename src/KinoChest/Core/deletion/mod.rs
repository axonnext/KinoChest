//! Delete (Move to Trash on Linux), in a context menu: what deleting a video or a whole show
//! covers, the question asked before anything is touched (Proceed or Abort), and what is said
//! once it is done. The files go to the Recycle Bin (the Trash on Linux), which `bin` names; no
//! video file is ever deleted outright.
//!
//! A video goes with its folder: the biggest folder that holds it and no other video, short of
//! the library's folder ([`folders_taken`]), goes whole, with everything else in it (subtitles,
//! samples, artwork). A video right in the library's folder, or whose own folder holds another
//! video, goes on its own. The catalog decides which folders the question names; Proceed checks
//! them on disk first ([`DeletePlan::bin_targets`]), and one that holds a video the catalog does not have
//! yet stays.

pub(crate) mod recycle;
use crate::Core::{
    models::{
        AxonCatalogRecord, AxonDirectoryCatalog, MediaSize, episode_display_line,
        movie_display_title,
    },
    omdb,
    parser::{EXTRA_LAST_TOKENS, EXTRAS_DIR_NAMES, is_sample_or_extra, parse_video_path},
    release_name::{self, PROVIDER_ID},
    scanner::{shown_key, videos_under},
    scores,
    shelf::{CoverTarget, cover_target, series_episodes, series_name},
};
use std::collections::{BTreeSet, HashSet};
use std::ops::Bound::{Included, Unbounded};
use std::path::{Component, Path, PathBuf};

/// What one Delete covers, and the question asked before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletePlan {
    /// Captured with the selection so Fix Match also invalidates an open
    /// confirmation. Only a movie with consistent IDs can have companions.
    clip_tags: Option<String>,
    /// The videos' record keys: one, or every episode of a show (in season and episode order).
    pub keys: Vec<String>,
    /// The folders that go whole with them (paths below the library's folder, parts joined with
    /// `/`), as [`folders_taken`] finds them.
    pub folders: Vec<String>,
    /// A whole show, rather than one video.
    pub is_series: bool,
    /// What messages call it: the file's name, or the show's.
    pub name: String,
    /// "Delete this movie?", "Delete this episode?", or "Delete this show?"
    pub question: String,
    /// What it is: "Heat (1995)", "Breaking Bad · Pilot · S01E01", "Breaking Bad (2008 - 2013)".
    pub title: String,
    /// Its file and size, or how many episodes and their size.
    pub detail: String,
    /// Where the files go, and that the catalog lets them go.
    pub note: String,
}

/// What Delete on `key` covers: the video, when `key` is a record key (a movie's or an
/// episode's) or a movie's cover key; every episode of the show in the library, when it is a
/// series' cover key. A record key is tried first, as a folder in a library could be named like
/// a cover key. `None` when the catalog has nothing for it.
pub fn plan(catalog: &AxonDirectoryCatalog, key: &str, bin: &str) -> Option<DeletePlan> {
    if let Some(record) = catalog.entries.get(key) {
        return Some(plan_video(catalog, key, record, bin));
    }
    match cover_target(key)? {
        CoverTarget::Movie(record_key) => catalog
            .entries
            .get(record_key)
            .map(|record| plan_video(catalog, record_key, record, bin)),
        CoverTarget::Series(group) => plan_series(catalog, group, bin),
    }
}

/// The folders that go whole when the videos `keys` are deleted: for each video, the biggest
/// folder that holds it and no other video the catalog has, short of the library's folder. None
/// for a video right in the library's folder, or whose own folder holds another video. Sorted,
/// and none inside another.
pub fn folders_taken(catalog: &AxonDirectoryCatalog, keys: &[String]) -> Vec<String> {
    // Keep the trailing slash. "Season 1/" is a contiguous range of the
    // catalogue even when "Season 1 Extras/" and "Season 10/" exist.
    // Each folder needs one check, however many episodes share it.
    let mut candidates = HashSet::new();
    for key in keys {
        for (end, _) in key.rmatch_indices('/') {
            if !candidates.insert(&key[..=end]) {
                // An earlier key already supplied all higher ancestors.
                break;
            }
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let deleting: HashSet<&str> = keys.iter().map(String::as_str).collect();
    let mut eligible = BTreeSet::new();
    crate::Core::parallel::select(
        candidates.into_iter(),
        64,
        |prefix| {
            let mut members = catalog
                .entries
                .range::<str, _>((Included(prefix), Unbounded))
                .take_while(|(key, _)| key.starts_with(prefix));
            members
                .all(|(key, _)| deleting.contains(key.as_str()))
                .then_some(&prefix[..prefix.len() - 1])
        },
        |folder| {
            eligible.insert(folder);
        },
    );
    // If a higher ancestor qualifies, every intervening folder does
    // too. A single parent lookup is enough to suppress nested results.
    eligible
        .iter()
        .copied()
        .filter(|folder| {
            folder
                .rsplit_once('/')
                .is_none_or(|(parent, _)| !eligible.contains(parent))
        })
        .map(str::to_owned)
        .collect()
}

/// A folder as the question and the messages name it: its path in the library's folder, as the
/// system writes paths (`Movies\Arrival (2016)` on Windows).
fn folder_named(folder: &str) -> String {
    shown_key(folder)
}

// A movie title can end in "Trailer". Require a deliberate clip label,
// a numbered marker, or a release year/tag immediately before the label.
const CLIP_SEPARATORS: [char; 8] = ['.', '-', '_', ' ', '(', ')', '[', ']'];

fn clip_prefix(stem: &str) -> Option<&str> {
    let source = stem.trim_end_matches(CLIP_SEPARATORS);
    let token = source.rsplit(CLIP_SEPARATORS).next()?;
    let marker = token.trim_end_matches(|c: char| c.is_ascii_digit());
    if !EXTRA_LAST_TOKENS.contains(&marker) {
        return None;
    }
    let rest = source.strip_suffix(token)?;
    // Preserve closing brackets so a trailing [imdb-tt…] tag stays intact.
    let prefix = rest.trim_end_matches(['.', '-', '_', ' ', '(', '[']);
    let previous = prefix
        .trim_end_matches(CLIP_SEPARATORS)
        .rsplit(CLIP_SEPARATORS)
        .next()?;
    let explicit = rest.trim_end().ends_with(['-', '[', '('])
        || marker != token
        || (previous.len() == 4 && release_name::read_folder(prefix).year.is_some())
        || release_name::in_date_or_tag(previous, 0);
    (explicit && !prefix.is_empty()).then_some(prefix)
}

// The display parser can stop at a release tag in the middle of a title.
// Compare every word and number as well, so e.g. Opus 14 and Opus 25 differ.
fn clip_words(name: &str) -> Vec<String> {
    PROVIDER_ID
        .replace_all(name, " ")
        .split(CLIP_SEPARATORS)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

// A trailer may omit IDs. It may never add a tag the movie's catalogue
// entry and relative path do not support, or resolve contradictory evidence.
fn clip_ids_agree(evidence: &str, clip: &str) -> bool {
    let mut known: [Option<&str>; 3] = [None; 3];
    for (source, is_clip) in [(evidence, false), (clip, true)] {
        for tag in PROVIDER_ID.find_iter(source) {
            let text = tag.as_str();
            let Some((provider, id)) = text[1..text.len() - 1].split_once('-') else {
                return false;
            };
            let slot = if provider.eq_ignore_ascii_case("imdb") {
                0
            } else if provider.eq_ignore_ascii_case("tmdb") {
                1
            } else {
                2
            };
            match known[slot] {
                Some(other) if !id.eq_ignore_ascii_case(other) => return false,
                None if is_clip => return false,
                _ => known[slot] = Some(id),
            }
        }
    }
    true
}

/// A label alone never authorises recycling an unselected file. The clip
/// must name a selected feature in its own folder or just above a clip folder.
fn is_companion_clip(
    path: &Path,
    library_root: &Path,
    selected: &[PathBuf],
    saved_tags: &str,
) -> bool {
    // Never recycle a clip which Stable would treat as an ordinary video.
    if !is_sample_or_extra(path, library_root) {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let stem = stem.to_ascii_lowercase();
    let Some(prefix) = clip_prefix(&stem) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    if path.to_str().is_none() || parse_video_path(path, Some(library_root)).is_episode() {
        return false;
    }
    let clip = release_name::read_folder(prefix);
    if clip.title.is_empty() || clip.episode.is_some() {
        return false;
    }
    let in_extras = parent
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| EXTRAS_DIR_NAMES.contains(&s.to_lowercase().as_str()));
    let words = clip_words(prefix);
    if words.is_empty() {
        return false;
    }
    selected.iter().any(|feature| {
        if feature.parent() != Some(parent) && !(in_extras && feature.parent() == parent.parent()) {
            return false;
        }
        let Some(name) = feature.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        let movie = release_name::read_file(&name.to_ascii_lowercase());
        if movie.episode.is_some()
            || movie.title != clip.title
            || clip.year.is_some_and(|year| movie.year != Some(year))
        {
            return false;
        }
        let Some(feature_stem) = feature.file_stem().and_then(|s| s.to_str()) else {
            return false;
        };
        let mut feature_words = clip_words(&feature_stem.to_ascii_lowercase());
        if feature_words != words
            && clip.year.is_none()
            && let Some(year) = movie.year
            && feature_words.last() == Some(&year.to_string())
        {
            feature_words.pop();
        }
        if feature_words != words {
            return false;
        }
        // Require agreement with both the catalogue and all provider tags
        // in the relative path. An unverified tag cannot authorise deletion.
        let Some(relative) = feature
            .strip_prefix(library_root)
            .ok()
            .and_then(Path::to_str)
        else {
            return false;
        };
        let evidence = format!("{relative} {saved_tags}");
        clip_ids_agree(&evidence, &stem)
    })
}

fn clip_tags(record: &AxonCatalogRecord, key: &str) -> Option<String> {
    let AxonCatalogRecord::Movie {
        title,
        imdb_id,
        imdb_url,
        tmdb_id,
        ..
    } = record
    else {
        return None;
    };
    // Fix Match can correct a misnamed feature without changing its
    // filename. A trailer with the old name may belong to a different
    // film, even when neither filename includes a provider ID.
    let mut parts = key.rsplit('/');
    let parsed = release_name::read_file(parts.next()?);
    let file_title = omdb::comparable_title(&parsed.title);
    let year = record.start_year_num();
    if (year != 0 && parsed.year.is_some_and(|n| n != year))
        || (!scores::missing(title) && omdb::comparable_title(title) != file_title)
    {
        return None;
    }
    // "Heat (1986)/Heat.mkv" can sit beside an undated Heat-trailer
    // even after the feature is matched to Heat (1995). A dated
    // collection folder with a different title says nothing about it.
    let mut known_year = (year != 0).then_some(year).or(parsed.year);
    for folder in parts.filter(|name| name.bytes().any(|b| b.is_ascii_digit())) {
        let named = release_name::read_folder(folder);
        if let Some(folder_year) = named.year
            && omdb::comparable_title(&named.title) == file_title
        {
            if known_year.is_some_and(|n| n != folder_year) {
                return None;
            }
            known_year = Some(folder_year);
        }
    }
    let mut tags = String::new();
    if let Some(id) = crate::Core::imdb_data::verified_identity(imdb_id, imdb_url)? {
        tags.push_str(&format!(
            "{{imdb-{}}}",
            crate::Core::imdb_data::title_id(id)
        ));
    }
    if !scores::missing(tmdb_id) {
        let id = crate::Core::models::native_id(tmdb_id)?;
        tags.push_str(&format!("{{tmdb-{id}}}"));
    }
    Some(tags)
}

fn plan_video(
    catalog: &AxonDirectoryCatalog,
    key: &str,
    record: &AxonCatalogRecord,
    bin: &str,
) -> DeletePlan {
    let (question, title) = match record {
        AxonCatalogRecord::Movie { title, year, .. } => {
            let name = crate::Core::shelf::movie_name(title, record.raw_filename());
            ("Delete this movie?", movie_display_title(name, year))
        }
        AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            episode_name,
            season_number,
            episode_number,
            ..
        } => {
            let mut name = show_name.trim();
            if scores::missing(name) {
                name = "";
                if let Some(group) = catalog.series_links.key(record) {
                    let episodes = series_episodes(catalog, &group);
                    name = series_name(episodes.iter().map(|(_, episode)| *episode));
                }
                if name.is_empty() {
                    name = record.raw_filename();
                }
            }
            let label = episode_display_line(episode_name, *season_number, *episode_number);
            ("Delete this episode?", format!("{name} · {label}"))
        }
    };
    let file = record.raw_filename().to_string();
    let keys = vec![key.to_string()];
    let folders = folders_taken(catalog, &keys);
    let note = match folders.first() {
        Some(folder) => format!(
            "The video goes to the {bin}. The folder {} and all its contents go with it only if the folder passes the final check.",
            folder_named(folder)
        ),
        None => format!(
            "The file goes to the {bin}, where it can be restored from, and the video comes out \
             of the catalogue."
        ),
    };
    DeletePlan {
        clip_tags: clip_tags(record, key),
        keys,
        folders,
        is_series: false,
        detail: format!("{file} · {}", MediaSize::from(record.fingerprint()).label()),
        name: file,
        question: question.to_string(),
        title,
        note,
    }
}

fn plan_series(catalog: &AxonDirectoryCatalog, group: &str, bin: &str) -> Option<DeletePlan> {
    let episodes = series_episodes(catalog, group);
    episodes.first()?;
    let (show_name, _, years) =
        crate::Core::shelf::SeriesPlayback::in_order(&episodes).heading(&episodes);
    let count = episodes.len();
    let mut total = MediaSize::default();
    let mut keys = Vec::with_capacity(count);
    crate::Core::parallel::project(
        episodes.into_iter(),
        256,
        |(key, episode)| (key.clone(), episode.fingerprint()),
        |(key, fingerprint)| {
            keys.push(key);
            total.include(fingerprint);
        },
    );
    let size = total.label();
    let folders = folders_taken(catalog, &keys);
    let note = match folders.as_slice() {
        [] if count == 1 => format!(
            "The file goes to the {bin}, where it can be restored from, and the show comes out of the catalogue."
        ),
        [] => format!(
            "Their files go to the {bin}, where they can be restored from, and the show comes out of the catalogue."
        ),
        [folder] => format!(
            "The show goes to the {bin}. The folder {} and all its contents go with it only if the folder passes the final check.",
            folder_named(folder)
        ),
        folders => format!(
            "The show goes to the {bin}. Each of its {} folders goes with it, including all its contents, only if it passes the final check.",
            folders.len()
        ),
    };
    Some(DeletePlan {
        clip_tags: None,
        keys,
        folders,
        is_series: true,
        name: show_name.to_owned(),
        question: "Delete this show?".to_string(),
        title: movie_display_title(show_name, years),
        detail: if count == 1 {
            format!("Its one episode · {size}")
        } else {
            format!("All {count} episodes · {size}")
        },
        note,
    })
}

/// Why a folder the question named stays, its videos going one by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptBecause {
    /// A temporary download can still be growing.
    UnfinishedDownload,
    /// It holds a video Delete was not asked about (one no scan has catalogued yet, say).
    AnotherVideo,
    /// It, or a folder in it, cannot be read, so what it holds cannot be told.
    Unreadable,
    /// It is, or holds, the folder of a library.
    Library,
    /// A registered library could not be resolved, so overlap is unknown.
    LibraryUnavailable,
}

/// Whether a folder the question named goes whole, as [`DeletePlan::bin_targets`] found it on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderDecision {
    Whole,
    Kept(KeptBecause),
}

#[cfg(test)]
pub fn bin_targets(
    root: &Path,
    folders: &[PathBuf],
    files: &[PathBuf],
    ignore_samples: bool,
    libraries: &[PathBuf],
) -> BinTargets {
    checked_targets(
        root,
        folders,
        files,
        ignore_samples.then_some(""),
        libraries,
    )
}

impl DeletePlan {
    pub fn bin_targets(
        &self,
        root: &Path,
        folders: &[PathBuf],
        files: &[PathBuf],
        ignore_samples: bool,
        libraries: &[PathBuf],
    ) -> BinTargets {
        let tags = self.clip_tags.as_deref().filter(|_| ignore_samples);
        checked_targets(root, folders, files, tags, libraries)
    }
}

/// What Proceed moves to the bin, as [`DeletePlan::bin_targets`] found it on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BinTargets {
    /// For each folder the question named, in its order: whether it goes whole.
    pub folders: Vec<FolderDecision>,
    /// The files that go one by one: those in no folder that goes whole.
    pub loose: Vec<PathBuf>,
}

/// Whether `inner` is `outer` or lies in it (letter case ignored on Windows, whose file names
/// ignore it).
fn within(outer: &Path, inner: &Path) -> bool {
    let folded = |part: Component| {
        let text = part.as_os_str().to_string_lossy().into_owned();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    let mut inner = inner.components();
    outer.components().all(|part| {
        inner
            .next()
            .is_some_and(|other| folded(part) == folded(other))
    })
}

/// What Proceed moves to the bin for a Delete in the library at `root` of the video files
/// `files`: each folder the question named (`folders`, full paths) that holds no video but those
/// (with verified movie tags allowing explicitly labelled companion clips), whole; the files
/// in no such folder, one by one. A folder that holds another video, that cannot be read whole,
/// or that is (or holds) the folder of a library (`libraries`), stays. Blocking: it reads the
/// folders.
fn checked_targets(
    root: &Path,
    folders: &[PathBuf],
    files: &[PathBuf],
    clip_tags: Option<&str>,
    libraries: &[PathBuf],
) -> BinTargets {
    let deleting: HashSet<&Path> = files.iter().map(PathBuf::as_path).collect();
    let decisions: Vec<FolderDecision> = folders
        .iter()
        .map(|folder| {
            let (Ok(base), Ok(actual)) = (root.canonicalize(), folder.canonicalize()) else {
                return FolderDecision::Kept(KeptBecause::Unreadable);
            };
            if base == actual || !within(&base, &actual) {
                return FolderDecision::Kept(KeptBecause::Unreadable);
            }
            if libraries.iter().any(|library| within(folder, library)) {
                return FolderDecision::Kept(KeptBecause::Library);
            }
            // An unavailable library can be an alias for a directory here.
            // Preserve the folder without claiming that overlap was verified.
            let mut unavailable = false;
            for library in libraries {
                match library.canonicalize() {
                    Ok(registered) if within(&actual, &registered) => {
                        return FolderDecision::Kept(KeptBecause::Library);
                    }
                    Ok(_) => {}
                    Err(_) => unavailable = true,
                }
            }
            if unavailable {
                return FolderDecision::Kept(KeptBecause::LibraryUnavailable);
            }
            // A previous scan may have hidden a show or skipped a whole subtree
            // as extras. Check every video on disk before moving a folder.
            match videos_under(folder, root, false) {
                Err(reason) => FolderDecision::Kept(reason),
                Ok(videos)
                    if files.iter().any(|p| p.starts_with(folder))
                        && files
                            .iter()
                            .filter(|p| p.starts_with(folder))
                            .all(|p| videos.contains(p))
                        && videos.iter().all(|video| {
                            deleting.contains(video.as_path())
                                || clip_tags
                                    .is_some_and(|tags| is_companion_clip(video, root, files, tags))
                        }) =>
                {
                    FolderDecision::Whole
                }
                Ok(_) => FolderDecision::Kept(KeptBecause::AnotherVideo),
            }
        })
        .collect();
    let loose = files
        .iter()
        .filter(|file| {
            !folders.iter().zip(&decisions).any(|(folder, decision)| {
                *decision == FolderDecision::Whole && file.starts_with(folder)
            })
        })
        .cloned()
        .collect();
    BinTargets {
        folders: decisions,
        loose,
    }
}

/// What became of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOutcome {
    /// It is in the bin.
    Moved,
    /// It was not there to move.
    Missing,
    /// It is where it was, for this reason.
    Failed(String),
}

/// What became of a folder the question named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderOutcome {
    /// It is in the bin, with everything in it.
    Moved,
    /// It stayed, and its videos went one by one (see [`KeptBecause`]).
    Kept(KeptBecause),
    /// It was to go whole, but did not (it was not there, or the bin would not take it): what
    /// became of its videos says why.
    NotMoved,
}

/// `text` as a sentence, ending with a full stop.
fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// What a finished Delete says: what went to the bin (each video's file, `outcomes`, and each
/// folder the question named, `folders`: its path in the library's folder, parts joined with
/// `/`), and what did not and why.
pub fn outcome_message(
    plan: &DeletePlan,
    outcomes: &[(PathBuf, FileOutcome)],
    folders: &[(String, FolderOutcome)],
    bin: &str,
) -> String {
    let name = &plan.name;
    let moved_folders: Vec<&str> = folders
        .iter()
        .filter(|(_, outcome)| *outcome == FolderOutcome::Moved)
        .map(|(folder, _)| folder.as_str())
        .collect();
    // The folders that stayed, each in a sentence of its own.
    let kept: String = folders
        .iter()
        .filter_map(|(folder, outcome)| match outcome {
            FolderOutcome::Kept(because) => Some(format!(
                " The folder {} stays: {}",
                folder_named(folder),
                match because {
                    KeptBecause::UnfinishedDownload => "it holds an unfinished download.",
                    KeptBecause::AnotherVideo => "it holds another video.",
                    KeptBecause::Unreadable => "what it holds could not all be read.",
                    KeptBecause::Library => "it holds a library's folder.",
                    KeptBecause::LibraryUnavailable => {
                        "KinoChest could not verify the location of another library."
                    }
                }
            )),
            _ => None,
        })
        .collect();
    // What went with the videos: ", with its folder X" or ", with the folder X" (or "the 3
    // folders that held them").
    let with = |its: &str| match moved_folders.as_slice() {
        [] => String::new(),
        [folder] => format!(", with {its} folder {}", folder_named(folder)),
        many => format!(", with the {} folders that held them", many.len()),
    };
    if !plan.is_series || outcomes.len() == 1 {
        let what = if plan.is_series {
            format!("the episode of {name}")
        } else {
            name.clone()
        };
        return match outcomes.first() {
            Some((_, FileOutcome::Moved)) => {
                format!("Moved {what} to the {bin}{}.{kept}", with("its"))
            }
            Some((path, FileOutcome::Missing)) => format!(
                "File not found: {}. Rescan to update the catalogue.{kept}",
                path.display()
            ),
            Some((_, FileOutcome::Failed(reason))) => {
                format!(
                    "Could not move {what} to the {bin}: {}{kept}",
                    sentence(reason)
                )
            }
            None => String::new(),
        };
    }
    let total = outcomes.len();
    let moved = outcomes
        .iter()
        .filter(|(_, outcome)| *outcome == FileOutcome::Moved)
        .count();
    let missing = outcomes
        .iter()
        .filter(|(_, outcome)| *outcome == FileOutcome::Missing)
        .count();
    let failed: Vec<&str> = outcomes
        .iter()
        .filter_map(|(_, outcome)| match outcome {
            FileOutcome::Failed(reason) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    let mut text = if moved == total {
        format!(
            "Moved all {total} episodes of {name} to the {bin}{}.",
            with("the")
        )
    } else if moved == 0 {
        format!("None of the {total} episodes of {name} went to the {bin}.")
    } else {
        format!(
            "Moved {moved} of the {total} episodes of {name} to the {bin}{}.",
            with("the")
        )
    };
    text.push_str(&kept);
    if let Some(reason) = failed.first() {
        text.push_str(&format!(
            " {} could not be moved: {}",
            failed.len(),
            sentence(reason)
        ));
    }
    if missing > 0 {
        text.push_str(&format!(
            " {missing} {} not found; rescan to update the catalogue.",
            if missing == 1 { "was" } else { "were" }
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        models::{ExtendedDetails, FileFingerprint},
        shelf::{movie_cover_key, series_cover_key},
    };

    const GB: u64 = 1024 * 1024 * 1024;

    fn movie(title: &str, file: &str, bytes: u64) -> AxonCatalogRecord {
        AxonCatalogRecord::Movie {
            title: title.into(),
            year: "1995".into(),
            imdb_id: "tt0113277".into(),
            imdb_url: "https://www.imdb.com/title/tt0113277/".into(),
            raw_filename: file.into(),
            file_path: format!("/lib/{file}"),
            watched: false,
            fingerprint: FileFingerprint {
                size_bytes: bytes,
                modified_unix_secs: 1,
                modified_subsec_nanos: 0,
                object: None,
            },
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            tmdb_id: String::new(),
            omdb_pending: false,
            imdb_rated_unix_secs: 0,
            collection: String::new(),
            collection_tmdb_id: String::new(),
            collection_checked_unix_secs: 0,
            scores_checked_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn episode(name: &str, season: u32, number: u32, bytes: u64) -> AxonCatalogRecord {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name: "Breaking Bad".into(),
            year_display: "2008 - 2013".into(),
            series_imdb_id: "tt0903747".into(),
            series_imdb_url: "https://www.imdb.com/title/tt0903747/".into(),
            episode_name: name.into(),
            season_number: Some(season),
            episode_number: number,
            episode_imdb_id: String::new(),
            episode_imdb_url: String::new(),
            raw_filename: format!("Breaking.Bad.S0{season}E0{number}.mkv"),
            file_path: String::new(),
            watched: false,
            fingerprint: FileFingerprint {
                size_bytes: bytes,
                modified_unix_secs: 1,
                modified_subsec_nanos: 0,
                object: None,
            },
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            series_tvdb_id: String::new(),
            episode_tvdb_id: String::new(),
            omdb_pending: false,
            series_tmdb_id: String::new(),
            episode_tmdb_id: String::new(),
            series_plot: String::new(),
            series_imdb_rating: String::new(),
            imdb_rated_unix_secs: 0,
            imdb_listed_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn library() -> AxonDirectoryCatalog {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, record) in [
            ("Heat.1995.mkv", movie("Heat", "Heat.1995.mkv", 3 * GB / 2)),
            ("BB/s2e1.mkv", episode("Seven Thirty-Seven", 2, 1, GB)),
            ("BB/s1e2.mkv", episode("Cat's in the Bag...", 1, 2, GB)),
            ("BB/s1e1.mkv", episode("Pilot", 1, 1, 2 * GB)),
        ] {
            catalog.entries.insert(key.to_string(), record);
        }
        catalog
    }

    #[test]
    fn deletion_prompts_use_a_known_show_name_or_the_file() {
        let mut catalog = library();
        let key = series_cover_key("id:tt0903747");
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } =
            catalog.entries.get_mut("BB/s1e1.mkv").unwrap()
        {
            show_name.clear();
        }
        let series = plan(&catalog, &key, "Recycle Bin").unwrap();
        assert_eq!(series.name, "Breaking Bad");
        assert_eq!(series.title, "Breaking Bad (2008 - 2013)");
        let pilot = plan(&catalog, "BB/s1e1.mkv", "Recycle Bin").unwrap();
        assert_eq!(pilot.title, "Breaking Bad · Pilot · S01E01");
        for record in catalog.entries.values_mut() {
            if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = record {
                show_name.clear();
            }
        }
        let series = plan(&catalog, &key, "Recycle Bin").unwrap();
        assert_eq!(series.name, "Breaking.Bad.S01E01.mkv");
        let pilot = plan(&catalog, "BB/s1e1.mkv", "Recycle Bin").unwrap();
        assert_eq!(pilot.title, "Breaking.Bad.S01E01.mkv · Pilot · S01E01");
    }

    #[test]
    fn delete_preview_does_not_quote_a_partial_size_as_the_full_total() {
        let mut catalog = library();
        let series = series_cover_key("id:tt0903747");
        for (key, total) in [
            ("BB/s1e1.mkv", "≥ 2.00 GB"),
            ("BB/s1e2.mkv", "≥ 1.00 GB"),
            ("BB/s2e1.mkv", "—"),
        ] {
            catalog
                .entries
                .get_mut(key)
                .unwrap()
                .set_fingerprint(FileFingerprint::default());
            let prompt = plan(&catalog, &series, "Recycle Bin").unwrap();
            assert_eq!(prompt.detail, format!("All 3 episodes · {total}"));
            assert!(
                plan(&catalog, key, "Recycle Bin")
                    .unwrap()
                    .detail
                    .ends_with(" · —")
            );
        }
        let file = "Heat.1995.mkv";
        let empty = FileFingerprint {
            modified_unix_secs: 1,
            ..Default::default()
        };
        for (fp, label) in [(empty, "0 B"), (FileFingerprint::default(), "—")] {
            catalog.entries.get_mut(file).unwrap().set_fingerprint(fp);
            assert_eq!(
                plan(&catalog, file, "Recycle Bin").unwrap().detail,
                format!("{file} · {label}")
            );
        }
    }

    #[test]
    fn a_video_or_a_whole_show_is_asked_about_first() {
        let catalog = library();
        let heat = plan(&catalog, "Heat.1995.mkv", "Recycle Bin").unwrap();
        assert_eq!(heat.keys, vec!["Heat.1995.mkv"]);
        assert!(!heat.is_series);
        assert_eq!(heat.question, "Delete this movie?");
        assert_eq!(heat.title, "Heat (1995)");
        assert_eq!(heat.detail, "Heat.1995.mkv · 1.50 GB");
        assert_eq!(heat.name, "Heat.1995.mkv");
        assert!(heat.note.starts_with("The file goes to the Recycle Bin"));
        // A movie's cover asks the same.
        assert_eq!(
            plan(&catalog, &movie_cover_key("Heat.1995.mkv"), "Recycle Bin"),
            Some(heat)
        );

        let pilot = plan(&catalog, "BB/s1e1.mkv", "Trash").unwrap();
        assert_eq!(pilot.question, "Delete this episode?");
        assert_eq!(pilot.title, "Breaking Bad · Pilot · S01E01");
        assert!(pilot.note.starts_with("The file goes to the Trash"));

        // A show: every episode, in season and episode order, the show's name for messages.
        let show = plan(&catalog, &series_cover_key("id:tt0903747"), "Recycle Bin").unwrap();
        assert!(show.is_series);
        assert_eq!(show.keys, vec!["BB/s1e1.mkv", "BB/s1e2.mkv", "BB/s2e1.mkv"]);
        assert_eq!(show.question, "Delete this show?");
        assert_eq!(show.title, "Breaking Bad (2008 - 2013)");
        assert_eq!(show.detail, "All 3 episodes · 4.00 GB");
        assert_eq!(show.name, "Breaking Bad");
        assert_eq!(show.folders, vec!["BB"], "its folder holds nothing else");
        assert_eq!(
            show.note,
            "The show goes to the Recycle Bin. The folder BB and all its contents go with it only if the folder passes the final check."
        );
        // One episode, whose folder holds the others: the file alone.
        assert!(pilot.folders.is_empty());
        // A movie right in the library's folder: the file alone.
        let heat = plan(&catalog, "Heat.1995.mkv", "Recycle Bin").unwrap();
        assert!(heat.folders.is_empty());

        // Nothing to delete: no question.
        assert_eq!(plan(&catalog, "gone.mkv", "Recycle Bin"), None);
        assert_eq!(
            plan(&catalog, &series_cover_key("id:tt0000000"), "Recycle Bin"),
            None
        );
    }

    #[test]
    fn what_is_said_once_it_is_done() {
        let catalog = library();
        let heat = plan(&catalog, "Heat.1995.mkv", "Recycle Bin").unwrap();
        let path = PathBuf::from("/lib/Heat.1995.mkv");
        let one = |outcome: FileOutcome| {
            outcome_message(&heat, &[(path.clone(), outcome)], &[], "Recycle Bin")
        };
        assert_eq!(
            one(FileOutcome::Moved),
            "Moved Heat.1995.mkv to the Recycle Bin."
        );
        assert_eq!(
            one(FileOutcome::Missing),
            "File not found: /lib/Heat.1995.mkv. Rescan to update the catalogue."
        );
        assert_eq!(
            one(FileOutcome::Failed("access is denied".into())),
            "Could not move Heat.1995.mkv to the Recycle Bin: access is denied."
        );

        let show = plan(&catalog, &series_cover_key("id:tt0903747"), "Trash").unwrap();
        let three = |outcomes: [FileOutcome; 3]| {
            let outcomes: Vec<(PathBuf, FileOutcome)> = outcomes
                .into_iter()
                .map(|outcome| (PathBuf::from("/lib/x.mkv"), outcome))
                .collect();
            outcome_message(&show, &outcomes, &[], "Trash")
        };
        use FileOutcome::{Failed, Missing, Moved};
        assert_eq!(
            three([Moved, Moved, Moved]),
            "Moved all 3 episodes of Breaking Bad to the Trash."
        );
        assert_eq!(
            three([Moved, Failed("no Trash on this drive".into()), Missing]),
            "Moved 1 of the 3 episodes of Breaking Bad to the Trash. 1 could not be moved: no \
             Trash on this drive. 1 was not found; rescan to update the catalogue."
        );
        assert_eq!(
            three([Missing, Missing, Failed("busy.".into())]),
            "None of the 3 episodes of Breaking Bad went to the Trash. 1 could not be moved: \
             busy. 2 were not found; rescan to update the catalogue."
        );
        // A show of one episode is spoken of as that episode.
        let mut lone = show.clone();
        lone.keys.truncate(1);
        assert_eq!(
            outcome_message(&lone, &[(PathBuf::from("/lib/x.mkv"), Moved)], &[], "Trash"),
            "Moved the episode of Breaking Bad to the Trash."
        );
    }

    #[test]
    fn what_is_said_of_the_folders() {
        let mut catalog = library();
        catalog.entries.insert(
            "Arrival (2016)/Arrival.2016.mkv".to_string(),
            movie("Arrival", "Arrival.2016.mkv", GB),
        );
        let arrival = plan(&catalog, "Arrival (2016)/Arrival.2016.mkv", "Recycle Bin").unwrap();
        let file = [(
            PathBuf::from("/lib/Arrival (2016)/Arrival.2016.mkv"),
            FileOutcome::Moved,
        )];
        let folder = |outcome| [("Arrival (2016)".to_string(), outcome)];
        assert!(
            arrival
                .note
                .contains("only if the folder passes the final check")
        );
        let kept = folder(FolderOutcome::Kept(KeptBecause::UnfinishedDownload));
        assert!(
            outcome_message(&arrival, &file, &kept, "Recycle Bin").contains("unfinished download")
        );
        assert_eq!(
            outcome_message(
                &arrival,
                &file,
                &folder(FolderOutcome::Moved),
                "Recycle Bin"
            ),
            "Moved Arrival.2016.mkv to the Recycle Bin, with its folder Arrival (2016)."
        );
        assert_eq!(
            outcome_message(
                &arrival,
                &file,
                &folder(FolderOutcome::Kept(KeptBecause::AnotherVideo)),
                "Recycle Bin"
            ),
            "Moved Arrival.2016.mkv to the Recycle Bin. The folder Arrival (2016) stays: it \
             holds another video."
        );

        let show = plan(&catalog, &series_cover_key("id:tt0903747"), "Trash").unwrap();
        let three: Vec<(PathBuf, FileOutcome)> = (0..3)
            .map(|_| (PathBuf::from("/lib/BB/x.mkv"), FileOutcome::Moved))
            .collect();
        assert_eq!(
            outcome_message(
                &show,
                &three,
                &[("BB".to_string(), FolderOutcome::Moved)],
                "Trash"
            ),
            "Moved all 3 episodes of Breaking Bad to the Trash, with the folder BB."
        );
        assert_eq!(
            outcome_message(
                &show,
                &three,
                &[
                    ("BB/Season 1".to_string(), FolderOutcome::Moved),
                    ("BB/Season 2".to_string(), FolderOutcome::Moved),
                    (
                        "BB/Specials".to_string(),
                        FolderOutcome::Kept(KeptBecause::Unreadable)
                    ),
                ],
                "Trash"
            ),
            format!(
                "Moved all 3 episodes of Breaking Bad to the Trash, with the 2 folders that held \
                 them. The folder {} stays: what it holds could not all be read.",
                shown_key("BB/Specials")
            )
        );
    }

    #[test]
    fn a_video_goes_with_the_biggest_folder_that_holds_no_other() {
        let mut catalog = AxonDirectoryCatalog::default();
        for key in [
            "Up.2009.mkv",
            "Arrival (2016)/Arrival.2016.mkv",
            "Pines/Pines 1.mkv",
            "Pines/Pines 2.mkv",
            "Dark Matter/Season 1/S01E01.mkv",
            "Dark Matter/Season 1/S01E02.mkv",
            "Dark Matter/Season 2/S02E01.mkv",
            "Movies/Horror/Alien (1979)/Alien.mkv",
            "Movies/Horror/Jaws (1975)/Jaws.mkv",
            "Movies/Drama/Her (2013)/Her.mkv",
        ] {
            catalog
                .entries
                .insert(key.to_string(), movie("X", "x.mkv", 1));
        }
        fn taken_from(catalog: &AxonDirectoryCatalog, keys: &[&str]) -> Vec<String> {
            let keys: Vec<String> = keys.iter().map(|key| key.to_string()).collect();
            folders_taken(catalog, &keys)
        }
        let taken = |keys: &[&str]| taken_from(&catalog, keys);
        // Right in the library's folder: no folder.
        assert!(taken(&["Up.2009.mkv"]).is_empty());
        // Its own folder.
        assert_eq!(
            taken(&["Arrival (2016)/Arrival.2016.mkv"]),
            ["Arrival (2016)"]
        );
        // A folder holding another video stays, until its last video goes.
        assert!(taken(&["Pines/Pines 1.mkv"]).is_empty());
        assert_eq!(
            taken(&["Pines/Pines 1.mkv", "Pines/Pines 2.mkv"]),
            ["Pines"]
        );
        // One episode of a season holding others; a season of its own; a whole show.
        assert!(taken(&["Dark Matter/Season 1/S01E01.mkv"]).is_empty());
        assert_eq!(
            taken(&["Dark Matter/Season 2/S02E01.mkv"]),
            ["Dark Matter/Season 2"]
        );
        assert_eq!(
            taken(&[
                "Dark Matter/Season 1/S01E01.mkv",
                "Dark Matter/Season 1/S01E02.mkv",
                "Dark Matter/Season 2/S02E01.mkv",
            ]),
            ["Dark Matter"],
            "the show's folder, not each season's"
        );
        // Up to a folder that holds another video, and no further.
        assert_eq!(
            taken(&["Movies/Horror/Alien (1979)/Alien.mkv"]),
            ["Movies/Horror/Alien (1979)"]
        );
        assert_eq!(
            taken(&[
                "Movies/Horror/Alien (1979)/Alien.mkv",
                "Movies/Horror/Jaws (1975)/Jaws.mkv"
            ]),
            ["Movies/Horror"]
        );
        // A folder named like the start of another's name is not taken for it.
        catalog.entries.insert(
            "Arrival (2016) Extras/Arrival.Extras.mkv".to_string(),
            movie("X", "x.mkv", 1),
        );
        assert_eq!(
            taken_from(&catalog, &["Arrival (2016)/Arrival.2016.mkv"]),
            ["Arrival (2016)"]
        );
    }

    #[test]
    fn folder_ranges_agree_with_a_full_catalogue_scan_for_every_selection() {
        let paths = [
            "film.mkv",
            "Été/Season 1/Disc A/first.mkv",
            "Été/Season 1/Disc A/second.mkv",
            "Été/Season 1/Disc B/last.mkv",
            "Été/Season 1/loose.mkv",
            "Été/Season 1 Extras/bonus.mkv",
            "Été/Season 10/first.mkv",
            "Été.plus/second.mkv",
            "Été0/other.mkv",
        ];
        let mut catalog = AxonDirectoryCatalog::default();
        for path in paths {
            catalog.entries.insert(path.into(), movie("X", "x.mkv", 1));
        }
        for mask in 0..(1usize << paths.len()) {
            let mut selected: Vec<String> = paths
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, path)| path.to_string())
                .collect();
            // Walk from the root towards each video. The first folder
            // without another video is the biggest one that may go.
            let mut expected = BTreeSet::new();
            for key in &selected {
                for (end, _) in key.match_indices('/') {
                    if !catalog
                        .entries
                        .keys()
                        .any(|other| !selected.contains(other) && other.starts_with(&key[..=end]))
                    {
                        expected.insert(key[..end].to_owned());
                        break;
                    }
                }
            }
            selected.reverse();
            if let Some(key) = selected.first().cloned() {
                selected.push(key);
            }
            assert_eq!(
                folders_taken(&catalog, &selected),
                expected.into_iter().collect::<Vec<_>>(),
                "selection {mask}"
            );
        }
    }

    #[test]
    fn large_recycle_preview_keeps_episode_order_and_checks_every_folder_across_batches() {
        let mut catalog = AxonDirectoryCatalog::default();
        let count = crate::Core::parallel::ROW_BATCH + 3;
        let mut keys = Vec::new();
        let mut expected_folders = Vec::new();
        for number in 1..=count {
            // Catalogue order is the reverse of episode order.
            let folder = format!("Series/Part {:05}", count - number);
            let key = format!("{folder}/episode.mkv");
            let mut record = episode("Episode", 1, number as u32, 1);
            if number == count {
                record.set_fingerprint(FileFingerprint::default());
            }
            catalog.entries.insert(key.clone(), record);
            keys.push(key);
            if number == 1 || number == crate::Core::parallel::ROW_BATCH || number == count {
                catalog.entries.insert(
                    format!("{folder}/Extras/other.mkv"),
                    movie("Other", "other.mkv", 1),
                );
            } else {
                expected_folders.push(folder);
            }
        }
        expected_folders.reverse();
        let preview = plan(&catalog, &series_cover_key("id:tt0903747"), "Trash").unwrap();
        assert_eq!(preview.keys, keys);
        assert_eq!(preview.folders, expected_folders);
        let measured = crate::Core::models::format_file_size((count - 1) as u128);
        assert_eq!(
            preview.detail,
            format!("All {count} episodes · ≥ {measured}")
        );
        // One new file at the end of the catalogue invalidates the plan.
        catalog.entries.insert(
            format!("{}/new.mkv", preview.folders.last().unwrap()),
            movie("New", "new.mkv", 1),
        );
        expected_folders.pop();
        let revised = plan(&catalog, &series_cover_key("id:tt0903747"), "Trash").unwrap();
        assert_ne!(preview, revised);
        assert_eq!(revised.folders, expected_folders);
    }

    #[test]
    fn an_unavailable_library_preserves_the_folder_without_claiming_it_is_nested() {
        let root = std::env::temp_dir().join(format!(
            "kinochest-offline-library-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = root.join("Films");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("Heat.1995.mkv");
        std::fs::write(&file, b"video").unwrap();
        let locate = |libraries: &[PathBuf]| {
            bin_targets(
                &root,
                std::slice::from_ref(&folder),
                std::slice::from_ref(&file),
                true,
                libraries,
            )
        };
        let offline = root.join("Unavailable");
        let targets = locate(std::slice::from_ref(&offline));
        let nested = locate(&[offline, folder.clone()]);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(nested.folders, [FolderDecision::Kept(KeptBecause::Library)]);
        assert_eq!(targets.loose, std::slice::from_ref(&file));
        let FolderDecision::Kept(reason) = targets.folders[0] else {
            panic!("the folder must be preserved");
        };
        let heat = plan(&library(), "Heat.1995.mkv", "Recycle Bin").unwrap();
        let message = outcome_message(
            &heat,
            &[(file, FileOutcome::Moved)],
            &[("Films".into(), FolderOutcome::Kept(reason))],
            "Recycle Bin",
        );
        assert!(
            message.contains("could not verify the location"),
            "{message}"
        );
        assert!(!message.contains("holds a library"), "{message}");
    }

    #[test]
    fn companion_ids_must_agree_with_the_catalogue_and_folder() {
        let root = std::env::temp_dir().join(format!(
            "kinochest-id-clips-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for folder_name in ["Films", "Heat (1995) {tvdb-42}"] {
            let folder = root.join(folder_name);
            std::fs::create_dir_all(&folder).unwrap();
            let key = format!("{folder_name}/Heat (1995).mkv");
            let selected = root.join(&key);
            std::fs::write(&selected, b"video").unwrap();
            let mut record = movie("Heat", "Heat (1995).mkv", 5);
            record.set_manual_match(true);
            if let AxonCatalogRecord::Movie { tmdb_id, .. } = &mut record {
                *tmdb_id = "51".to_string();
            }
            let mut catalog = AxonDirectoryCatalog::default();
            catalog.entries.insert(key.clone(), record);
            let plan = plan(&catalog, &key, "Recycle Bin").unwrap();
            for (tag, agrees) in [
                ("imdb-tt0113277", true),
                ("imdb-tt0113278", false),
                ("tmdb-51", true),
                ("tmdb-52", false),
                ("tvdb-42", folder_name != "Films"),
                ("tvdb-43", false),
            ] {
                let clip = folder.join(format!("Heat (1995) {{{tag}}}-trailer.mkv"));
                std::fs::write(&clip, b"video").unwrap();
                for ignore in [false, true] {
                    let decision = plan.bin_targets(
                        &root,
                        std::slice::from_ref(&folder),
                        std::slice::from_ref(&selected),
                        ignore,
                        std::slice::from_ref(&root),
                    );
                    assert_eq!(
                        decision.folders == [FolderDecision::Whole],
                        agrees && ignore,
                        "{folder_name} {tag}"
                    );
                }
                std::fs::remove_file(clip).unwrap();
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_disputed_match_or_missing_tag_cannot_authorise_a_clip() {
        let mut record = movie("Heat", "Heat (1995).mkv", 5);
        let tags = clip_tags(&record, "Heat (1995).mkv").unwrap();
        assert!(clip_ids_agree(&tags, "[IMDB-tt0113277]"));
        assert!(!clip_ids_agree(&tags, "[TMDB-51]"));
        assert!(!clip_ids_agree("Heat {tmdb-51} [tmdb-52]", "Heat-trailer"));
        if let AxonCatalogRecord::Movie { imdb_id, .. } = &mut record {
            *imdb_id = "tt0113278".into();
        }
        assert_eq!(clip_tags(&record, "Heat (1995).mkv"), None);
        assert_eq!(clip_tags(&episode("Pilot", 1, 1, 5), "Pilot.mkv"), None);
    }

    #[test]
    fn corrected_title_or_year_protects_an_untagged_trailer_for_the_old_match() {
        let root = std::env::temp_dir().join(format!(
            "kinochest-corrected-clip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = root.join("Films");
        std::fs::create_dir_all(&folder).unwrap();
        let key = "Films/Heat.1995.mkv";
        let feature = root.join(key);
        std::fs::write(&feature, b"movie").unwrap();
        std::fs::write(folder.join("Heat.1995-trailer.mkv"), b"clip").unwrap();
        for (title, saved_year, same) in [
            ("HEAT", "1995", true),
            ("Heat", "1986", false),
            ("Other Film", "1995", false),
        ] {
            let mut entry = movie(title, "Heat.1995.mkv", 5);
            entry.set_manual_match(true);
            if let AxonCatalogRecord::Movie { year, .. } = &mut entry {
                *year = saved_year.to_owned();
            }
            let mut catalog = AxonDirectoryCatalog::default();
            catalog.entries.insert(key.into(), entry);
            let decision = plan(&catalog, key, "Recycle Bin").unwrap().bin_targets(
                &root,
                std::slice::from_ref(&folder),
                std::slice::from_ref(&feature),
                true,
                std::slice::from_ref(&root),
            );
            if same {
                assert_eq!(decision.folders, [FolderDecision::Whole]);
            } else {
                assert_eq!(
                    decision.folders,
                    [FolderDecision::Kept(KeptBecause::AnotherVideo)]
                );
                assert_eq!(decision.loose, std::slice::from_ref(&feature));
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_movie_folder_can_be_the_only_year_on_an_unselected_trailer() {
        let root = std::env::temp_dir().join(format!(
            "kinochest-folder-year-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (name, whole) in [
            ("Heat (1986)", false),
            ("HEAT.1986/Disc 1", false),
            ("Heat (1995)", true),
            ("Collection (1986)", true),
        ] {
            let folder = root.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let key = format!("{name}/Heat.mkv");
            let feature = root.join(&key);
            std::fs::write(&feature, b"movie").unwrap();
            std::fs::write(folder.join("Heat-trailer.mkv"), b"clip").unwrap();
            let mut catalog = AxonDirectoryCatalog::default();
            let mut entry = movie("Heat", "Heat.mkv", 5);
            entry.set_manual_match(true);
            catalog.entries.insert(key.clone(), entry);
            let plan = plan(&catalog, &key, "Recycle Bin").unwrap();
            let targets = plan.bin_targets(
                &root,
                &[root.join(&plan.folders[0])],
                std::slice::from_ref(&feature),
                true,
                std::slice::from_ref(&root),
            );
            if whole {
                assert_eq!(targets.folders, [FolderDecision::Whole], "{name}");
                assert!(targets.loose.is_empty());
            } else {
                assert_eq!(
                    targets.folders,
                    [FolderDecision::Kept(KeptBecause::AnotherVideo)],
                    "{name}"
                );
                assert_eq!(targets.loose, [feature]);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changing_only_a_provider_id_invalidates_delete_confirmation() {
        let mut catalog = library();
        let key = "Heat.1995.mkv";
        let original = plan(&catalog, key, "Recycle Bin").unwrap();
        let AxonCatalogRecord::Movie { tmdb_id, .. } = catalog.entries.get_mut(key).unwrap() else {
            panic!("expected a movie");
        };
        *tmdb_id = "51".into();
        let revised = plan(&catalog, key, "Recycle Bin").unwrap();
        assert_eq!(original.title, revised.title);
        assert_eq!(original.keys, revised.keys);
        assert_ne!(original, revised);
    }

    #[test]
    fn poster_title_parsing_must_not_discard_words_when_recycling() {
        let root = Path::new("Films");
        for (main, other) in [
            ("Sketches Opus 14 (2016)", "Sketches Opus 25 (2016)"),
            ("The Hunt (2016)", "The Hunt (2016) - Another Story"),
            ("Hometown 4K Run (2020)", "Hometown 4K Parade (2020)"),
            ("Shorts 2K Run (2020)", "Shorts 4K Run (2020)"),
        ] {
            let selected = [root.join(format!("{main}.mkv"))];
            assert!(
                !is_companion_clip(
                    &root.join(format!("{other}-trailer.mkv")),
                    root,
                    &selected,
                    ""
                ),
                "{other}"
            );
        }
    }

    #[test]
    fn proceed_checks_the_folders_on_disk_first() {
        let root = std::env::temp_dir().join(format!(
            "kinochest-deletion-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let write = |rel: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let arrival = write("Arrival (2016)/Arrival.2016.mkv");
        write("Arrival (2016)/Arrival.2016.srt");
        write("Arrival (2016)/Sample/arrival-sample.mkv");
        let heat = write("Heat (1995)/Heat.1995.mkv");
        write("Heat (1995)/Heat.1995.Directors.Cut.mkv");
        let up = write("Up.2009.mkv");
        let folders = [root.join("Arrival (2016)"), root.join("Heat (1995)")];
        let targets = bin_targets(
            &root,
            &folders,
            &[arrival.clone(), heat.clone(), up.clone()],
            true,
            std::slice::from_ref(&root),
        );
        // Arrival's folder holds a sample and subtitles besides it: it goes whole. Heat's holds
        // another cut no scan has catalogued yet: it stays, and Heat goes on its own.
        assert_eq!(
            targets.folders,
            [
                FolderDecision::Whole,
                FolderDecision::Kept(KeptBecause::AnotherVideo)
            ]
        );
        assert_eq!(targets.loose, [heat.clone(), up.clone()]);
        // Even if the catalogue pre-dates the filter fix, a directory
        // name alone must never authorise taking an unselected video.
        for name in [
            "Arrival (2016)/Extras/Season 01/Extras.S01E01.mkv",
            "Arrival (2016)/Extras/Other film.mkv",
            "Arrival (2016)/Extras/Arrival (2016).mkv",
            "Arrival (2016)/Arrival (2016)-trailer.1080p.mkv",
            "Arrival (2016)/The Long, Long Trailer.1080p.mkv",
            "Arrival (2016)/The.Long.Long.Trailer.1080p.mkv",
            "Arrival (2016)/Another Movie (2016)-trailer.mkv",
            "Arrival (2016)/Arrival (1996)-trailer.mkv",
            "Arrival (2016)/Trailer.mkv",
            "Arrival (2016)/Extras/Show.S01E02-trailer.mkv",
        ] {
            let extra = write(name);
            let targets = bin_targets(
                &root,
                &folders[..1],
                std::slice::from_ref(&arrival),
                true,
                std::slice::from_ref(&root),
            );
            assert_eq!(
                targets.folders,
                [FolderDecision::Kept(KeptBecause::AnotherVideo)],
                "{name}"
            );
            assert_eq!(targets.loose, std::slice::from_ref(&arrival));
            std::fs::remove_file(extra).unwrap();
        }
        // Samples kept as videos (Settings) are videos the folder holds.
        let targets = bin_targets(
            &root,
            &folders[..1],
            std::slice::from_ref(&arrival),
            false,
            &[],
        );
        assert_eq!(
            targets.folders,
            [FolderDecision::Kept(KeptBecause::AnotherVideo)]
        );
        // A folder that holds a library's folder, or that is not there, stays.
        let inner_library = root.join("Arrival (2016)/Sample");
        let targets = bin_targets(
            &root,
            &folders[..1],
            std::slice::from_ref(&arrival),
            true,
            &[inner_library],
        );
        assert_eq!(
            targets.folders,
            [FolderDecision::Kept(KeptBecause::Library)]
        );
        let gone = [root.join("Gone (2001)")];
        let targets = bin_targets(
            &root,
            &gone,
            &[root.join("Gone (2001)/Gone.mkv")],
            true,
            &[],
        );
        assert_eq!(
            targets.folders,
            [FolderDecision::Kept(KeptBecause::Unreadable)]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_failed_single_video_move_explains_why_its_folder_was_kept() {
        let mut catalog = library();
        let key = "Films/Film.mkv";
        catalog
            .entries
            .insert(key.to_owned(), movie("Film", "Film.mkv", 42));
        let selected = plan(&catalog, key, "Recycle Bin").unwrap();
        let folders = [("Films".into(), FolderOutcome::Kept(KeptBecause::Library))];
        for (outcome, expected) in [
            (FileOutcome::Failed("busy".into()), "busy."),
            (FileOutcome::Missing, "File not found"),
        ] {
            let message = outcome_message(
                &selected,
                &[(PathBuf::from(key), outcome)],
                &folders,
                "Recycle Bin",
            );
            assert!(message.contains(expected), "{message}");
            assert!(
                message.contains("The folder Films stays: it holds a library's folder."),
                "{message}"
            );
        }
    }
}
