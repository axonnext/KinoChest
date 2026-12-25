//! IMDb's own ratings, from the files IMDb publishes for personal and non-commercial use at
//! <https://datasets.imdbws.com/>, refreshed daily. OMDb's copy of IMDb's data misses ratings
//! IMDb has (episodes OMDb knows without their ratings, a show too new for OMDb to have) and
//! keeps others long after IMDb's have moved, so a title's rating is IMDb's own wherever IMDb has
//! one, and OMDb's otherwise: `title.ratings.tsv.gz` gives every rated title's rating, and
//! `title.episode.tsv.gz` the IMDb IDs of the episodes OMDb gave none, which the ratings then
//! cover too.
//!
//! The files are downloaded only when something is due: a title's ratings are taken again a day
//! after they were last taken (a new title's at once), and an episode IMDb's list did not have
//! is looked for again a week later. A ratings file taken earlier in the session serves the
//! passes within a day of it. The daily download needs no key. An explicit check for
//! missing episode scores can also consult OMDb by verified ID when a key is set.
//! IMDb asks software that uses its files to
//! credit it ([`CREDIT`]), which About KinoChest does.

use crate::Core::{
    models::{AxonCatalogRecord, AxonDirectoryCatalog},
    parallel,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flate2::read::MultiGzDecoder;

const BASICS: &str = "title.basics.tsv.gz";
const MAX_REPLAY_ARCHIVE: u64 = 512 * 1024 * 1024;
const HEADER: &[u8] =
    b"tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres";

enum Source {
    Public(reqwest::blocking::Client, Box<dyn Fn(Progress)>, PathBuf),
    #[cfg(test)]
    Directory(PathBuf),
}

impl Source {
    fn read<T>(
        &self,
        file: &'static str,
        cancel: &AtomicBool,
        parse: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
    ) -> Result<T, String> {
        match self {
            Self::Public(http, progress, _) => {
                download_with_progress(http, DATASETS, file, cancel, Some(progress.as_ref()), parse)
            }
            #[cfg(test)]
            Self::Directory(dir) => {
                let source = File::open(dir.join(file)).map_err(|err| err.to_string())?;
                decode(ActiveReader { source, cancel }, file, cancel, parse)
            }
        }
    }

    // When a first pass discovers series IDs, a second pass must use the
    // same snapshot. Store the compressed data once, with a bounded size.
    fn replayable(&self, dataset: &'static str, cancel: &AtomicBool) -> Result<File, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("IMDb download cancelled".into());
        }
        match self {
            Self::Public(http, progress, catalog_path) => {
                let dir = catalog_path
                    .parent()
                    .ok_or("Missing catalogue data directory")?;
                download_archive(
                    http,
                    DATASETS,
                    dataset,
                    dir,
                    cancel,
                    progress.as_ref(),
                    MAX_REPLAY_ARCHIVE,
                )
            }
            #[cfg(test)]
            Self::Directory(dir) => File::open(dir.join(dataset)).map_err(|err| err.to_string()),
        }
    }

    fn read_replay<T>(
        &self,
        dataset: &'static str,
        stage: &'static str,
        file: &mut File,
        cancel: &AtomicBool,
        parse: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
    ) -> Result<T, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("IMDb download cancelled".into());
        }
        file.rewind().map_err(|err| err.to_string())?;
        let report = match self {
            Self::Public(_, progress, _) => Some(progress.as_ref() as &dyn Fn(Progress)),
            #[cfg(test)]
            Self::Directory(_) => None,
        };
        let mut input = Meter {
            stage,
            total: file.metadata().ok().map(|m| m.len()).filter(|n| *n > 0),
            received: 0,
            source: ActiveReader {
                source: file,
                cancel,
            },
            report,
            last: std::time::Instant::now(),
        };
        input.update();
        decode(input, dataset, cancel, parse)
    }
}

mod missing;
pub(crate) mod movies;
pub(crate) mod tv;
pub(crate) mod unsorted;
pub(crate) use missing::{Claims as EpisodeClaims, RatingNotes};
pub use missing::{MissingRatings, apply_missing_with_hidden};
#[cfg(test)]
pub(crate) use missing::{apply_missing, find_missing_in};
pub(crate) use missing::{
    can_check_missing, identity as verified_identity, placeholder as episode_placeholder,
    retain_consistent_matches,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SearchScope {
    Unmatched,
    Episodes,
    Both,
    Unsorted,
}
impl SearchScope {
    pub(crate) fn matches(self) -> bool {
        matches!(self, Self::Unmatched | Self::Both)
    }
    pub(crate) fn episodes(self) -> bool {
        matches!(self, Self::Episodes | Self::Both)
    }
}

#[derive(Default, Debug)]
pub(crate) struct SearchResults {
    pub sorting: unsorted::Report,
    pub movies: Vec<movies::Suggestion>,
    pub television: Vec<tv::Suggestion>,
    pub episodes: MissingRatings,
    pub ratings: Option<Arc<Ratings>>,
}

pub(crate) const OMDB_EPISODES: &str = "Checking missing episode ratings with OMDb";
pub(crate) struct Progress {
    pub stage: &'static str,
    pub received: u64,
    pub total: Option<u64>,
}

pub(crate) fn search(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    scope: SearchScope,
    providers: Option<(crate::Core::tmdb::TmdbToken, String)>,
    cancel: &Arc<AtomicBool>,
    catalog_path: PathBuf,
    progress: impl Fn(Progress) + 'static,
) -> Result<SearchResults, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("IMDb download cancelled".into());
    }
    let source = || {
        Ok(Source::Public(
            client(false)?,
            Box::new(progress),
            catalog_path,
        ))
    };
    if scope == SearchScope::Unsorted {
        let (genres, failed, conflicts) = providers
            .map(|(tmdb, omdb)| {
                crate::Core::unsorted_providers::lookup(catalog, tmdb, omdb, cancel.clone())
            })
            .unwrap_or_default();
        return unsorted::collect(catalog, cancel, source, genres, failed, conflicts);
    }
    let mut omdb = providers
        .filter(|(_, key)| scope.episodes() && !key.trim().is_empty())
        .map(|(_, key)| crate::Core::omdb::OmdbClient::new(key, Some(cancel.clone())));
    missing::collect(
        catalog,
        scope,
        crate::Core::unix_now(),
        cancel,
        hidden,
        source()?,
        omdb.as_mut(),
    )
}

#[cfg(test)]
pub(crate) fn search_in(
    catalog: &AxonDirectoryCatalog,
    scope: SearchScope,
    now: u64,
    cancel: &AtomicBool,
    directory: &std::path::Path,
) -> Result<SearchResults, String> {
    if scope == SearchScope::Unsorted {
        return unsorted::collect(
            catalog,
            cancel,
            || Ok(Source::Directory(directory.into())),
            BTreeMap::new(),
            false,
            BTreeSet::new(),
        );
    }
    missing::collect(
        catalog,
        scope,
        now,
        cancel,
        &BTreeMap::new(),
        Source::Directory(directory.into()),
        None,
    )
}

/// Where IMDb's files are downloaded from.
const DATASETS: &str = "https://datasets.imdbws.com";
/// Every rated title's rating: `tconst`, `averageRating`, `numVotes` (about 9 MB).
const RATINGS_FILE: &str = "title.ratings.tsv.gz";
/// Every episode's series and numbers: `tconst`, `parentTconst`, `seasonNumber`,
/// `episodeNumber` (about 56 MB).
const EPISODES_FILE: &str = "title.episode.tsv.gz";

/// The credit IMDb asks of software that uses its files, word for word.
pub const CREDIT: &str =
    "Information courtesy of IMDb (https://www.imdb.com). Used with permission.";

/// How long ratings taken from IMDb's file stand: IMDb refreshes the file daily.
pub const RATINGS_STAND_SECS: u64 = 24 * 60 * 60;
/// How long an episode IMDb's list did not have waits before it is looked for again.
pub const LISTING_STANDS_SECS: u64 = 7 * 24 * 60 * 60;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A whole download, the 56 MB episode list included, on a slow connection.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

// A canonical title number has at most ten digits. Leave the low byte for
// the score in tenths. Numeric order still groups all scores for one title.
// Keep this representation from the parser through to the lookup table so
// the full download and a second, unzipped table never coexist.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct RatedTitle(u64);

impl RatedTitle {
    fn number(&self) -> u64 {
        self.0 >> u8::BITS
    }

    fn tenths(&self) -> u8 {
        self.0 as u8
    }
}

/// IMDb's ratings in title number order and the download time in Unix seconds.
/// At eight bytes per rated title, 1.7 million titles occupy 13.6 MB.
#[derive(Default)]
pub struct Ratings {
    titles: Box<[RatedTitle]>,
    taken: u64,
}

/// How many titles, and when they were taken: not the million and more ratings themselves.
impl fmt::Debug for Ratings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ratings")
            .field("titles", &self.titles.len())
            .field("taken", &self.taken)
            .finish()
    }
}

impl Ratings {
    /// Reads IMDb's ratings file, unpacked: a line of headings, then a title a line, with its
    /// `tconst`, `averageRating`, and `numVotes` tab-separated. A line that does not read so is
    /// passed over. `taken` is when the file was downloaded.
    pub fn read(reader: impl BufRead, taken: u64) -> io::Result<Ratings> {
        let mut titles = Vec::new();
        batches::<3>(reader, b"tconst\taverageRating\tnumVotes", |rows| {
            let (usable, ratings) = rows.parse(|[id, rating, votes], out| {
                let (Some(number), Some(tenths), Some(1..)) =
                    (title_number(id), tenths_of(rating), plain_number(votes))
                else {
                    return false;
                };
                out.push(RatedTitle((number << u8::BITS) | u64::from(tenths)));
                true
            });
            for part in ratings {
                titles.extend(part);
            }
            usable
        })?;
        // Check the complete stream before dealing with duplicates, so
        // cancellation and late read errors still invalidate the download.
        if !titles.is_sorted_by(|a, b| a.number() < b.number()) {
            titles.sort_unstable();
            // Identical duplicates are harmless. A contradictory snapshot has
            // no trustworthy value for that title, regardless of input order.
            titles.dedup();
            if titles
                .windows(2)
                .any(|two| two[0].number() == two[1].number())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "conflicting ratings for the same IMDb title",
                ));
            }
        }
        Ok(Ratings {
            titles: titles.into_boxed_slice(),
            taken,
        })
    }

    /// When the file these ratings were read from was downloaded (Unix seconds).
    pub fn taken(&self) -> u64 {
        self.taken
    }

    /// IMDb's rating of a title, as IMDb shows it (`6.6`); `None` when IMDb has not rated it, or
    /// `imdb_id` is not an IMDb title ID.
    pub fn of(&self, imdb_id: &str) -> Option<String> {
        self.by_number(title_number(imdb_id.trim().as_bytes())?)
    }

    fn score_tenths(&self, number: u64) -> Option<u8> {
        // Compare the original query with the decoded ID. A caller passing
        // a larger number cannot wrap around and hit an unrelated title.
        let at = self
            .titles
            .binary_search_by_key(&number, RatedTitle::number)
            .ok()?;
        Some(self.titles[at].tenths())
    }

    fn by_number(&self, number: u64) -> Option<String> {
        let tenths = self.score_tenths(number)?;
        Some(format!("{}.{}", tenths / 10, tenths % 10))
    }
}

/// Numbered episodes by series IMDb ID.
pub type Listings = HashMap<u64, SeriesListing>;

#[derive(Default)]
pub struct SeriesListing {
    // Keep the original season, number and ID even for disputed episodes.
    // Removing a row could shift absolute numbers or hide a competing title.
    rows: Vec<(u32, u32, u64)>,
    disputed: HashSet<u64>,
    index: std::sync::OnceLock<EpisodeIndex>,
}

// A page may occur in several rows, some with unknown coordinates. Keep
// each known field to detect disagreement, but require a single complete
// row before the page can corroborate a numbered position.
#[derive(Clone, Copy)]
struct EpisodePage {
    parent: u64,
    season: Option<u32>,
    number: Option<u32>,
    numbered: bool,
}

impl EpisodePage {
    fn position(self) -> Option<(u32, u32)> {
        self.season.zip(self.number).filter(|_| self.numbered)
    }
}

type EpisodePages = HashMap<u64, Option<EpisodePage>>;

fn observe_page(
    pages: &mut EpisodePages,
    id: u64,
    parent: u64,
    season: Option<u32>,
    number: Option<u32>,
) {
    let numbered = season.is_some() && number.is_some();
    let entry = pages.entry(id).or_insert(Some(EpisodePage {
        parent,
        season,
        number,
        numbered,
    }));
    // None marks a permanent conflict for this snapshot.
    if let Some(known) = entry {
        if known.parent != parent
            || known.season.zip(season).is_some_and(|(a, b)| a != b)
            || known.number.zip(number).is_some_and(|(a, b)| a != b)
        {
            *entry = None;
        } else {
            known.season = known.season.or(season);
            known.number = known.number.or(number);
            known.numbered |= numbered;
        }
    }
}

/// Reads IMDb's episode list, unpacked (a line of headings, then an episode a line: `tconst`,
/// `parentTconst`, `seasonNumber`, `episodeNumber`, tab-separated), keeping the episodes of
/// `series` (numbers, as [`Listings`] has them) that IMDb gives a season and an episode number.
pub fn read_listings(reader: impl BufRead, series: &HashSet<u64>) -> io::Result<Listings> {
    read_listings_with(reader, series, |_, _, _, _| false)
}

// A saved episode page can identify a score without knowing the episode's
// position. Observe those pages during the same pass as the numbered rows.
// The observer tells us whether an unnumbered row was useful for that check.
fn read_listings_with(
    reader: impl BufRead,
    series: &HashSet<u64>,
    mut observe: impl FnMut(u64, u64, Option<u32>, Option<u32>) -> bool,
) -> io::Result<Listings> {
    let mut listings = Listings::new();
    let mut positions = HashMap::new();
    // An episode ID in a requested series may occur elsewhere as either
    // another series' episode or the series itself. Reserve both kinds of
    // external IDs in one bitmap, regardless of row order. Sparse large
    // IDs use a set so one unusual ID cannot size the whole bitmap.
    let mut external = Vec::<u64>::new();
    let mut large = HashSet::new();
    const BIT_LIMIT: u64 = 1 << 26;
    batches::<4>(
        reader,
        b"tconst\tparentTconst\tseasonNumber\tepisodeNumber",
        |rows| {
            let (mut usable, episodes) = rows.parse(|[id, parent, season, episode], out| {
                let (Some(number), Some(parent)) = (title_number(id), title_number(parent)) else {
                    return false;
                };
                if number == parent {
                    return false;
                }
                let (s, e) = (plain_number(season), plain_number(episode));
                if (s.is_none() && season != br"\N") || (e.is_none() && episode != br"\N") {
                    return false;
                }
                out.push((number, parent, s, e, series.contains(&parent)));
                s.is_some() && e.is_some()
            });
            for (number, parent, s, e, requested) in episodes.into_iter().flatten() {
                let recognised = observe(number, parent, s, e);
                if requested {
                    observe_page(&mut positions, number, parent, s, e);
                } else if !series.is_empty() {
                    for id in [number, parent] {
                        if id < BIT_LIMIT {
                            let index = (id >> 6) as usize;
                            if index >= external.len() {
                                external.resize(index + 1, 0);
                            }
                            external[index] |= 1u64 << (id & 63);
                        } else {
                            large.insert(id);
                        }
                    }
                }
                let (Some(season), Some(episode)) = (s, e) else {
                    // Never let an unknown position supply a number or shift
                    // absolute numbering, even for an explicitly saved page.
                    usable |= recognised;
                    continue;
                };
                if requested {
                    listings
                        .entry(parent)
                        .or_default()
                        .rows
                        .push((season, episode, number));
                }
            }
            usable
        },
    )?;
    // An external page can appear at the very end of the file. Check the
    // complete snapshot in windows of episodes across series, so hundreds
    // of short shows can use the same workers as one long-running show.
    // Only disputed series need a set. Move each set into its listing once
    // the workers have finished reading the rows.
    let mut disputes = HashMap::<u64, HashSet<u64>>::new();
    let episodes = listings
        .iter()
        .flat_map(|(&parent, listing)| listing.rows.iter().map(move |&(_, _, id)| (parent, id)));
    parallel::try_project(
        episodes,
        256,
        |(parent, id)| {
            if series.contains(&id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "conflicting series and episode identities in IMDb listings",
                ));
            }
            let disputed = positions[&id].is_none()
                || if id < BIT_LIMIT {
                    external
                        .get((id >> 6) as usize)
                        .is_some_and(|bits| bits & (1u64 << (id & 63)) != 0)
                } else {
                    large.contains(&id)
                };
            Ok(disputed.then_some((parent, id)))
        },
        |result| {
            if let Some((parent, id)) = result? {
                disputes.entry(parent).or_default().insert(id);
            }
            Ok::<_, io::Error>(())
        },
    )?;
    for (parent, ids) in disputes {
        listings.get_mut(&parent).unwrap().disputed = ids;
    }
    Ok(listings)
}

// Build the two ways of reading one immutable listing together. Keep
// disputed slots distinct from missing ones, even across a season break.
#[derive(Default)]
struct EpisodeIndex {
    slots: HashMap<(u32, u32), Option<u64>>,
    // Inclusive absolute numbers for consecutive regular seasons.
    ends: Vec<u32>,
    disputed_boundary: bool,
}

impl SeriesListing {
    fn index(&self) -> &EpisodeIndex {
        self.index.get_or_init(|| {
            let mut index = EpisodeIndex::default();
            let mut positions = HashMap::new();
            let mut lengths = BTreeMap::<u32, u32>::new();
            for &(season, episode, id) in &self.rows {
                let slot = (season, episode);
                let value = index.slots.entry(slot).or_insert(Some(id));
                if *value != Some(id) || self.disputed.contains(&id) {
                    *value = None;
                }
                let first = *positions.entry(id).or_insert(slot);
                if first != slot {
                    *value = None;
                    index.slots.insert(first, None);
                }
                if season != 0 {
                    let end = lengths.entry(season).or_default();
                    *end = (*end).max(episode);
                }
            }

            let mut total = 0u32;
            for (expected, (season, length)) in (1u32..).zip(lengths) {
                if season != expected || length == 0 {
                    break;
                }
                // Absolute numbers are u32. Any further season beyond
                // that range remains accessible by season and episode.
                total = total.saturating_add(length);
                index.ends.push(total);
                if index.slots[&(season, length)].is_none() {
                    index.disputed_boundary = true;
                    break;
                }
                if total == u32::MAX {
                    break;
                }
            }
            index
        })
    }
}

/// Return an episode only when its slot and ID agree in both directions.
/// A missing position is a completed check. Contradictory rows need a retry.
fn listed_entry(
    listing: &SeriesListing,
    season: Option<u32>,
    episode: u32,
) -> Result<Option<(u32, u32, u64)>, ()> {
    let position = match season {
        Some(season) => (season, episode),
        None => match counted_through(listing, episode)? {
            Some(position) => position,
            None => return Ok(None),
        },
    };
    match listing.index().slots.get(&position) {
        Some(Some(id)) => Ok(Some((position.0, position.1, *id))),
        Some(None) => Err(()),
        None => Ok(None),
    }
}

fn listed_episode(
    listing: &SeriesListing,
    season: Option<u32>,
    episode: u32,
) -> Result<Option<String>, ()> {
    Ok(listed_entry(listing, season, episode)?.map(|(_, _, id)| title_id(id)))
}

/// Season zero is excluded. A gap stops the count and a disputed finale
/// blocks only those absolute numbers that would have to cross it.
fn counted_through(listing: &SeriesListing, number: u32) -> Result<Option<(u32, u32)>, ()> {
    if number == 0 {
        return Ok(None);
    }
    let index = listing.index();
    let i = index.ends.partition_point(|&end| end < number);
    if i == index.ends.len() {
        return if index.disputed_boundary {
            Err(())
        } else {
            Ok(None)
        };
    }
    let offset = if i == 0 { 0 } else { index.ends[i - 1] };
    Ok(Some((i as u32 + 1, number - offset)))
}

// Retain only the verified coordinates of requested episode pages. The
// listing itself is released before ratings are downloaded. A saved copy
// may already use the other numbering system and require no lookup.
#[derive(Debug)]
pub(crate) struct VerifiedNumbering {
    pub(crate) parent: u64,
    pub(crate) season: u32,
    pub(crate) episode: u32,
    pub(crate) absolute: u32,
}

pub(crate) type NumberProofs = HashMap<u64, VerifiedNumbering>;

fn remember_numbering(
    proofs: &mut NumberProofs,
    listing: &SeriesListing,
    parent: u64,
    id: u64,
    season: Option<u32>,
    number: u32,
) {
    if let std::collections::hash_map::Entry::Vacant(slot) = proofs.entry(id)
        && let Some(proof) = verified_numbering(listing, parent, id, season, number)
    {
        slot.insert(proof);
    }
}

// Called only for a successful listing lookup. Check the opposite
// numbering independently against the very same IMDb snapshot.
fn verified_numbering(
    listing: &SeriesListing,
    parent: u64,
    id: u64,
    season: Option<u32>,
    number: u32,
) -> Option<VerifiedNumbering> {
    if number == 0 || season == Some(0) {
        return None;
    }
    let (season, episode, absolute) = match season {
        None => {
            let (season, episode) = counted_through(listing, number).ok()??;
            if listed_entry(listing, Some(season), episode).ok()??.2 != id {
                return None;
            }
            (season, episode, number)
        }
        Some(season) => {
            let ends = &listing.index().ends;
            let i = (season - 1) as usize;
            if i >= ends.len() {
                return None;
            }
            let offset = if i == 0 { 0 } else { ends[i - 1] };
            let absolute = number.checked_add(offset)?;
            if listed_entry(listing, None, absolute).ok()??.2 != id {
                return None;
            }
            (season, number, absolute)
        }
    };
    Some(VerifiedNumbering {
        parent,
        season,
        episode,
        absolute,
    })
}

/// An episode to look for in IMDb's list: its series' IMDb ID, and the file's season (none for
/// an `Episode N` file) and episode.
pub type EpisodeAsked = (String, Option<u32>, u32);

// Most records use the canonical URL written by KinoChest. Avoid allocating
// and parsing it again on every visit to the library.
fn page_id(url: &str) -> Option<Cow<'_, str>> {
    if !url.contains('/') {
        return None;
    }
    if let Some(id) = url
        .strip_prefix("https://www.imdb.com/title/")
        .and_then(|tail| tail.strip_suffix('/'))
        .filter(|id| valid_title_id(id))
    {
        return Some(Cow::Borrowed(id));
    }
    crate::Core::omdb::normalize_imdb_id(url).map(Cow::Owned)
}

/// The stored field and the saved link must describe the same title.
/// Preserve the spelling in the catalogue, including records with only a page URL.
pub(crate) fn rating_id(record: &AxonCatalogRecord) -> Cow<'_, str> {
    let (field, page) = match record {
        AxonCatalogRecord::Movie {
            imdb_id, imdb_url, ..
        } => (imdb_id, imdb_url),
        AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            ..
        } => (episode_imdb_id, episode_imdb_url),
    };
    let Some(Some(number)) = verified_identity(field, page) else {
        return Cow::Borrowed("");
    };
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = record
        && (verified_identity(series_imdb_id, "").flatten() == Some(number)
            || verified_identity("", series_imdb_url).flatten() == Some(number))
    {
        return Cow::Borrowed("");
    }
    if valid_title_id(field.trim()) {
        Cow::Borrowed(field.trim())
    } else {
        Cow::Owned(title_id(number))
    }
}

// Native episode identities can follow a different order. A provider
// that supplied only the series can still supply a useful episode title.
pub(crate) fn uses_provider_order(record: &AxonCatalogRecord) -> bool {
    let known = |value: &str| crate::Core::models::native_id(value).is_some();
    matches!(record, AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id, episode_tmdb_id, series_tvdb_id, series_tmdb_id,
        episode_name, season_number, episode_number, ..
    } if known(episode_tvdb_id) || known(episode_tmdb_id)
        || ((known(series_tvdb_id) || known(series_tmdb_id))
            && !episode_placeholder(episode_name, *season_number, *episode_number)))
}

/// IMDb's numbered list has no titles. Never let a daily lookup overrule
/// evidence that needs to be checked against the titles in a manual search.
fn episode_to_look_for(record: &AxonCatalogRecord) -> Option<EpisodeAsked> {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id,
        episode_imdb_url,
        series_imdb_id,
        series_imdb_url,
        season_number,
        episode_number,
        episode_name,
        ..
    } = record
    else {
        return None;
    };
    if *episode_number == 0
        || uses_provider_order(record)
        || verified_identity(episode_imdb_id, episode_imdb_url)?.is_some()
    {
        return None;
    }
    let series = verified_identity(series_imdb_id, series_imdb_url)??;
    // The daily file supplies numbers, never titles. A label such as
    // "The Episode" can look generic after title normalisation. Require
    // the same literal placeholder here and when applying a late reply.
    if !episode_placeholder(episode_name, *season_number, *episode_number)
        || crate::Core::lookup::rating_filename_title(record).is_some()
    {
        return None;
    }
    Some((title_id(series), *season_number, *episode_number))
}

// An imported series may have only a saved IMDb page. A disagreement between
// the field and page blocks the series score independently of the episode.
pub(crate) fn series_rating_id(record: &AxonCatalogRecord) -> Option<u64> {
    let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = record
    else {
        return None;
    };
    verified_identity(series_imdb_id, series_imdb_url)?
}

/// Whether something done at `then` (Unix seconds; 0 for never) is to be done again `now`, once
/// `stands` seconds have gone by. A time still to come (the clock was put back) is due.
fn is_due(then: u64, now: u64, stands: u64) -> bool {
    then == 0 || then > now || now - then >= stands
}

// Only the original title may use the clock rollback exception. A replacement
// at the same path can share a timestamp with the old title after a rescan.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FutureStamps {
    stamps: (u64, u64),
    title: String,
    series: Option<u64>,
    episode: Option<(Option<u32>, u32)>,
    rating: String,
    series_rating: String,
}

impl FutureStamps {
    fn unchanged(&self, record: &AxonCatalogRecord) -> bool {
        self.title.as_str() == rating_id(record).as_ref()
            && self.series == series_rating_id(record)
            && self.episode == record.episode_numbers()
            && self.rating == record.details().imdb_rating
            && self.series_rating == record.series_imdb_rating()
    }
}

/// What IMDb's files are wanted for, in the open library.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// Old cached tables must not overwrite a series rating while its newly identified
    /// episode is waiting for its own first rating.
    minimum_rating_time: u64,
    // Future timestamps seen before this pass, for clock rollback recovery.
    future_stamps: BTreeMap<String, FutureStamps>,
    /// Some title's ratings are due: none taken yet, or taken a day ago or more.
    pub ratings: bool,
    /// The episodes due to be looked for in IMDb's list (OMDb gave them no IMDb ID; never looked
    /// for, or not found a week ago or more), each once, in order.
    pub episodes: Vec<EpisodeAsked>,
}

impl Wanted {
    pub fn is_empty(&self) -> bool {
        !self.ratings && self.episodes.is_empty()
    }
}

/// Keep local ID disputes out of immediate follow-up requests. The catalogue
/// stays unmodified, so a later scan or a corrected match can try again.
#[derive(Default)]
pub(crate) struct DailyPass {
    blocked: BTreeSet<EpisodeAsked>,
}

impl DailyPass {
    pub(crate) fn wanted(&self, catalog: &AxonDirectoryCatalog, now: u64) -> Wanted {
        let mut pending = wanted(catalog, now);
        pending
            .episodes
            .retain(|asked| !self.blocked.contains(asked));
        pending
    }

    pub(crate) fn has_conflicts(&self) -> bool {
        !self.blocked.is_empty()
    }
}

// Inspect independent catalogue rows locally. Keep provider order, duplicate
// handling and clock corrections on the caller. A batch holds references,
// never another copy of the library or of the downloaded IMDb datasets.
pub(crate) fn visit_targets<'a, T: Send>(
    rows: impl Iterator<Item = (&'a String, &'a AxonCatalogRecord)>,
    inspect: impl Fn(&'a String, &'a AxonCatalogRecord) -> T + Sync,
    accept: impl FnMut(T),
) {
    parallel::project(rows, 1024, |(key, row)| inspect(key, row), accept);
}

/// A single movie or episode can request two files. Keep the clock
/// correction details out of normal batches unless the clock went back.
pub(crate) struct DailyTarget {
    ratings: bool,
    minimum: u64,
    episode: Option<EpisodeAsked>,
    future: Option<Box<(String, FutureStamps)>>,
}

#[derive(Default)]
pub(crate) struct DailyTargets {
    pending: Wanted,
    episodes: BTreeSet<EpisodeAsked>,
}

impl DailyTargets {
    pub(crate) fn push(&mut self, item: Option<DailyTarget>) {
        let Some(target) = item else { return };
        self.pending.ratings |= target.ratings;
        self.pending.minimum_rating_time = self.pending.minimum_rating_time.max(target.minimum);
        self.episodes.extend(target.episode);
        if let Some(future) = target.future {
            let (key, stamps) = *future;
            self.pending.future_stamps.insert(key, stamps);
        }
    }

    pub(crate) fn finish(mut self) -> Wanted {
        self.pending.episodes = self.episodes.into_iter().collect();
        self.pending
    }
}

pub(crate) fn daily_target(key: &str, record: &AxonCatalogRecord, now: u64) -> Option<DailyTarget> {
    let taken = record.imdb_rated_unix_secs();
    let listed = record.imdb_listed_unix_secs();
    let due = is_due(taken, now, RATINGS_STAND_SECS);
    let episode = if record.episode_numbers().is_some() && is_due(listed, now, LISTING_STANDS_SECS)
    {
        episode_to_look_for(record)
    } else {
        None
    };
    // When only a listing could be due, already identified episodes need
    // no further page checks. Keep the result of listing eligibility above.
    if !due && episode.is_none() {
        return None;
    }
    let series = series_rating_id(record);
    let title = rating_id(record);
    let ratings = due && (series.is_some() || !title.is_empty());
    if !ratings && episode.is_none() {
        return None;
    }
    // An ID found in this pass needs its first episode rating. A table
    // older than the series rating would be rejected by apply.
    let first = taken == 0 && !title.is_empty();
    let minimum = if first {
        listed.min(now)
    } else if episode.is_some() {
        taken.min(now)
    } else {
        0
    };
    let stamps = (
        if ratings && taken > now { taken } else { 0 },
        if (first || episode.is_some()) && listed > now {
            listed
        } else {
            0
        },
    );
    let future = (stamps != (0, 0)).then(|| {
        Box::new((
            key.to_owned(),
            FutureStamps {
                stamps,
                title: title.into_owned(),
                series,
                episode: record.episode_numbers(),
                rating: record.details().imdb_rating.clone(),
                series_rating: record.series_imdb_rating().to_owned(),
            },
        ))
    });
    Some(DailyTarget {
        ratings,
        minimum,
        episode,
        future,
    })
}

/// What the open library wants of IMDb's files now (see [`Wanted`]).
pub fn wanted(catalog: &AxonDirectoryCatalog, now: u64) -> Wanted {
    let mut targets = DailyTargets::default();
    parallel::select(
        catalog.entries.iter(),
        256,
        |(key, record)| daily_target(key, record, now),
        |item| targets.push(Some(item)),
    );
    targets.finish()
}

/// What IMDb's files answered.
#[derive(Debug)]
pub struct Found {
    numbering: NumberProofs,
    future_stamps: BTreeMap<String, FutureStamps>,
    /// IMDb's ratings, when they were wanted (or an episode's IMDb ID was found, which needs its
    /// rating): the file downloaded now, or the one from earlier in the session that still stood.
    pub ratings: Option<Arc<Ratings>>,
    /// Each episode looked for, with the IMDb ID IMDb's list gave it (`None` when it did not
    /// have it).
    pub episodes: Vec<(EpisodeAsked, Option<String>)>,
    /// When the episode list was downloaded (Unix seconds; 0 when it was not wanted).
    pub listed: u64,
}

impl Found {
    // Workers share the per-series OnceLock indexes. Only the caller records
    // replies and the first proof for each ID, in the original request order.
    fn lookup_episodes(
        &mut self,
        listings: &Listings,
        requests: &[EpisodeAsked],
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let active = || {
            if cancel.load(Ordering::Relaxed) {
                Err("IMDb download cancelled")
            } else {
                Ok(())
            }
        };
        let mut conflict = false;
        parallel::try_project(
            requests.iter(),
            64,
            |asked| {
                active()?;
                let (series, season, number) = asked;
                let result = title_number(series.as_bytes())
                    .and_then(|parent| listings.get(&parent).map(|listing| (parent, listing)))
                    .map_or(Ok(None), |(parent, listing)| {
                        let entry = listed_entry(listing, *season, *number)?;
                        Ok::<_, ()>(entry.map(|(_, _, id)| {
                            let proof = verified_numbering(listing, parent, id, *season, *number);
                            (title_id(id), proof.map(|p| (id, p)))
                        }))
                    });
                Ok::<_, &str>((asked, result))
            },
            |reply| {
                active()?;
                let (asked, result) = reply?;
                match result {
                    Ok(entry) => {
                        let id = entry.map(|(id, proof)| {
                            if let Some((page, proof)) = proof {
                                self.numbering.entry(page).or_insert(proof);
                            }
                            id
                        });
                        self.episodes.push((asked.clone(), id));
                    }
                    Err(()) => conflict = true,
                }
                Ok::<_, &str>(())
            },
        )?;
        Ok(conflict)
    }

    fn rollback_stamps(&self, key: &str, record: &AxonCatalogRecord) -> (u64, u64) {
        self.future_stamps
            .get(key)
            .filter(|before| before.unchanged(record))
            .map(|before| before.stamps)
            .unwrap_or_default()
    }

    // Assigning a first episode ID resets the record's shared rating
    // timestamp. An older listing must not erase a more recent series
    // check and make a stale ratings table acceptable on a second pass.
    // Use this same test before reserving a slot and before saving it.
    fn can_list(&self, record: &AxonCatalogRecord, rollback: (u64, u64)) -> bool {
        let rated = record.imdb_rated_unix_secs();
        let listed = record.imdb_listed_unix_secs();
        (self.listed >= listed || listed == rollback.1)
            && (self.listed >= rated || rated == rollback.0)
    }
}

/// Asks IMDb's files for what is `wanted`: the episode list when there are episodes to look for,
/// and the ratings when they are wanted (or an episode's ID was found), unless the `standing`
/// ones, taken earlier in the session less than a day before `now`, can be used. An error says
/// in words why a file could not be taken.
pub fn ask(
    wanted: &Wanted,
    standing: Option<Arc<Ratings>>,
    now: u64,
    cancel: &AtomicBool,
) -> Result<(Found, Option<String>), String> {
    collect_at(DATASETS, false, wanted, standing, now, cancel)
}

/// [`ask`], of the files at `base`; `direct` bypasses system proxies (for tests' local server).
#[cfg(test)]
fn ask_at(
    base: &str,
    direct: bool,
    wanted: &Wanted,
    standing: Option<Arc<Ratings>>,
    now: u64,
) -> Result<Found, String> {
    collect_at(base, direct, wanted, standing, now, &AtomicBool::new(false)).map(|(found, _)| found)
}

fn collect_at(
    base: &str,
    direct: bool,
    wanted: &Wanted,
    standing: Option<Arc<Ratings>>,
    now: u64,
    cancel: &AtomicBool,
) -> Result<(Found, Option<String>), String> {
    let http = client(direct)?;
    let mut found = Found {
        numbering: NumberProofs::default(),
        future_stamps: wanted.future_stamps.clone(),
        episodes: Vec::new(),
        listed: 0,
        ratings: None,
    };
    let mut problems = Vec::new();
    if !wanted.episodes.is_empty() {
        let series = wanted
            .episodes
            .iter()
            .filter_map(|(series, _, _)| title_number(series.as_bytes()))
            .collect();
        match download(&http, base, EPISODES_FILE, cancel, |reader| {
            read_listings(reader, &series)
        }) {
            Ok(listings) => {
                found.listed = now;
                if found.lookup_episodes(&listings, &wanted.episodes, cancel)? {
                    problems.push("IMDb supplied conflicting episode numbers".to_string());
                }
            }
            Err(problem) => problems.push(problem),
        }
    }
    if wanted.ratings || found.episodes.iter().any(|(_, id)| id.is_some()) {
        match standing.filter(|ratings| {
            wanted.future_stamps.is_empty()
                && ratings.taken() >= wanted.minimum_rating_time
                && !is_due(ratings.taken(), now, RATINGS_STAND_SECS)
        }) {
            Some(ratings) => found.ratings = Some(ratings),
            None => match download(&http, base, RATINGS_FILE, cancel, |reader| {
                Ratings::read(reader, now)
            }) {
                Ok(ratings) => found.ratings = Some(Arc::new(ratings)),
                Err(problem) => problems.push(problem),
            },
        }
    }
    let problem = (!problems.is_empty()).then(|| problems.join(". "));
    if found.ratings.is_none()
        && found.episodes.is_empty()
        && let Some(problem) = &problem
    {
        return Err(problem.clone());
    }
    Ok((found, problem))
}

#[cfg(test)]
pub fn apply(catalog: &mut AxonDirectoryCatalog, found: &Found) -> (bool, Vec<String>) {
    apply_with_hidden(catalog, &BTreeMap::new(), found, &mut DailyPass::default())
}

/// Apply episode IDs and ratings, retaining OMDb ratings where IMDb has none.
/// Return whether the display needs refreshing and the keys to save, in catalogue
/// order. A timestamp change alone requires saving but leaves the display intact.
pub(crate) fn apply_with_hidden(
    catalog: &mut AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    found: &Found,
    pass: &mut DailyPass,
) -> (bool, Vec<String>) {
    let mut looked_for: HashMap<&EpisodeAsked, &Option<String>> = found
        .episodes
        .iter()
        .map(|(asked, id)| (asked, id))
        .collect();
    // A number lookup must be safe for every copy, irrespective of the
    // order entries are saved. Exclude stale replies from new claims.
    if looked_for.values().any(|id| id.is_some()) {
        let mut claims = missing::Claims::existing(catalog.entries.values().chain(hidden.values()));
        let mut current_slots = HashSet::new();
        parallel::select(
            catalog.entries.iter(),
            256,
            |(key, record)| {
                if !found.can_list(record, found.rollback_stamps(key, record)) {
                    return None;
                }
                let asked = episode_to_look_for(record)?;
                let id = looked_for.get(&asked)?.as_deref()?;
                Some((asked, title_number(id.as_bytes()), record))
            },
            |(asked, number, record)| {
                current_slots.insert(asked);
                if let Some(number) = number {
                    claims.observe(number, record);
                }
            },
        );
        looked_for.retain(|asked, id| {
            // A vanished or rematched target makes the reply stale. Do
            // not suppress a later request for this slot in the same pass.
            if id.is_some() && !current_slots.contains(*asked) {
                return false;
            }
            let safe = id.as_deref().is_none_or(|value| {
                title_number(value.as_bytes()).is_some_and(|n| {
                    title_number(asked.0.as_bytes()) != Some(n)
                        && claims.permits_number(n, &found.numbering)
                })
            });
            if !safe {
                pass.blocked.insert((**asked).clone());
            }
            safe
        });
    }
    if looked_for.is_empty() && found.ratings.is_none() {
        return (false, Vec::new());
    }

    // All cross-file decisions are final. Workers only read each row and
    // the downloaded tables. Keep exclusive access and changes on the caller.
    let prepare = |key: &str, row: &AxonCatalogRecord| {
        let rollback = found.rollback_stamps(key, row);
        let listing = if !looked_for.is_empty() && found.can_list(row, rollback) {
            episode_to_look_for(row).and_then(|asked| looked_for.get(&asked).copied())
        } else {
            None
        };
        let ratings = found
            .ratings
            .as_deref()
            .and_then(|ratings| daily_scores(row, ratings, rollback));
        (listing, ratings)
    };
    let mut shown = false;
    let mut changed = Vec::new();
    let mut commit =
        |key: &String,
         row: &mut AxonCatalogRecord,
         (listing, scores): (Option<&Option<String>>, Option<DailyScores>)| {
            let mut visible = false;
            let mut stamped = false;
            if let Some(id) = listing {
                if let Some(id) = id
                    && !matches!(row, AxonCatalogRecord::TvSeriesEpisode { series_imdb_url, .. }
                    if page_id(series_imdb_url).as_deref() == Some(id.as_str()))
                {
                    visible = row.set_episode_imdb_id(id);
                }
                // Keep a listing even when there is no fresh ratings table.
                stamped = row.set_imdb_listed_unix_secs(found.listed);
            }
            if let Some(mut scores) = scores {
                // An episode with a new page had only a series score during
                // preparation. Rate the new page only if the assignment worked.
                if visible {
                    scores.title = scores.table.of(row.title_imdb_id());
                }
                if let Some(rating) = scores.title {
                    visible |= row.set_title_imdb_rating(&rating);
                }
                if let Some(rating) = scores.series {
                    visible |= row.set_series_imdb_rating(&rating);
                }
                stamped |= row.set_imdb_rated_unix_secs(scores.table.taken());
            }
            shown |= visible;
            if visible || stamped {
                changed.push(key.clone());
            }
        };
    // Keep mutable references local to this window so the caller can
    // commit in order, without searching the catalogue for every result.
    let mut rows = catalog.entries.iter_mut();
    while rows.len() > 0 {
        let window = rows.by_ref().take(parallel::ROW_BATCH);
        if window.len() < 512 || crate::Core::resources::local_limit() == 1 {
            for (key, row) in window {
                let result = prepare(key, row);
                commit(key, row, result);
            }
        } else {
            let batch: Vec<_> = window.collect();
            let results =
                parallel::map_limit(&batch, batch.len() / 256, |(key, row)| prepare(key, row));
            for ((key, row), result) in batch.into_iter().zip(results) {
                commit(key, row, result);
            }
        }
    }
    (shown, changed)
}

struct DailyScores<'a> {
    table: &'a Ratings,
    title: Option<String>,
    series: Option<String>,
}

/// Validate freshness before a new episode ID can reset the shared
/// timestamp. Only unidentified episodes can acquire a listing here, so
/// an existing title still has its previous listing as a lower bound.
fn daily_scores<'a>(
    record: &AxonCatalogRecord,
    table: &'a Ratings,
    (future_rated, future_listed): (u64, u64),
) -> Option<DailyScores<'a>> {
    let previous = record.imdb_rated_unix_secs();
    if table.taken() < previous && previous != future_rated {
        return None;
    }
    let title = rating_id(record);
    if previous == 0
        && valid_title_id(&title)
        && table.taken() < record.imdb_listed_unix_secs()
        && record.imdb_listed_unix_secs() != future_listed
    {
        return None;
    }
    let series = series_rating_id(record);
    if series.is_none() && title.is_empty() {
        return None;
    }
    Some(DailyScores {
        table,
        title: table.of(&title),
        series: series.and_then(|id| table.by_number(id)),
    })
}

/// The HTTP client the files are downloaded with.
fn client(direct: bool) -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT);
    if direct {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|_| "could not initialise IMDb's HTTP client".into())
}

/// Once a library has changed, stop consuming either stream at the next read.
struct ActiveReader<'a, R> {
    source: R,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for ActiveReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            // Interrupted is automatically retried by several readers.
            return Err(io::Error::other("IMDb download cancelled"));
        }
        self.source.read(bytes)
    }
}

/// Downloads one of IMDb's files and reads it, unpacked as it arrives, with `read`. An error
/// says in words why it could not be taken (the files' addresses hold nothing private).
fn download<T>(
    http: &reqwest::blocking::Client,
    base: &str,
    file: &str,
    cancel: &AtomicBool,
    read: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> Result<T, String> {
    download_with_progress(http, base, file, cancel, None, read)
}

// Measure compressed bytes at the network boundary. A response without
// Content-Length can report bytes received, but never a percentage.
struct Meter<'a, R> {
    source: R,
    stage: &'static str,
    received: u64,
    total: Option<u64>,
    report: Option<&'a dyn Fn(Progress)>,
    last: std::time::Instant,
}
impl<R> Meter<'_, R> {
    fn update(&mut self) {
        if let Some(report) = self.report {
            report(Progress {
                stage: self.stage,
                received: self.received,
                total: self.total,
            });
            self.last = std::time::Instant::now();
        }
    }
}
impl<R: Read> Read for Meter<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read(buf)?;
        self.received = self.received.saturating_add(n as u64);
        if self.report.is_some() && (n == 0 || self.last.elapsed() >= Duration::from_millis(250)) {
            self.update();
        }
        Ok(n)
    }
}

fn download_with_progress<T>(
    http: &reqwest::blocking::Client,
    base: &str,
    file: &str,
    cancel: &AtomicBool,
    report: Option<&dyn Fn(Progress)>,
    read: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> Result<T, String> {
    let compressed = compressed_stream(http, base, file, cancel, report)?;
    decode(compressed, file, cancel, read)
}

fn decode<T>(
    compressed: impl Read,
    file: &str,
    cancel: &AtomicBool,
    read: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> Result<T, String> {
    // A truncated second gzip member invalidates the entire dataset, even
    // if a caller has already found everything it was looking for.
    let source = MultiGzDecoder::new(compressed);
    let mut reader = BufReader::with_capacity(1 << 16, ActiveReader { source, cancel });
    let result = read(&mut reader).and_then(|value| {
        io::copy(&mut reader, &mut io::sink())?;
        Ok(value)
    });
    result.map_err(|err| format!("IMDb's {file} could not be read ({err})"))
}

fn compressed_stream<'a>(
    http: &reqwest::blocking::Client,
    base: &str,
    file: &str,
    cancel: &'a AtomicBool,
    report: Option<&'a dyn Fn(Progress)>,
) -> Result<Meter<'a, ActiveReader<'a, reqwest::blocking::Response>>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("IMDb download cancelled".into());
    }
    let stage = match file {
        EPISODES_FILE => "Episode listings",
        RATINGS_FILE => "Ratings",
        BASICS => "Titles",
        _ => "IMDb data",
    };
    if let Some(report) = report {
        report(Progress {
            stage,
            received: 0,
            total: None,
        });
    }
    let response = http.get(format!("{base}/{file}")).send().map_err(|err| {
        if err.is_timeout() {
            format!("IMDb did not send {file} in time")
        } else if err.is_connect() {
            "could not connect to IMDb (check the internet connection)".to_string()
        } else {
            format!("network error while downloading IMDb's {file}")
        }
    })?;
    let status = response.status();
    // No byte range was requested. Even a complete first gzip member of
    // a partial response cannot describe the whole ratings or episode file.
    if status != reqwest::StatusCode::OK {
        return Err(format!("IMDb answered HTTP {} for {file}", status.as_u16()));
    }
    if response
        .headers()
        .contains_key(reqwest::header::CONTENT_RANGE)
    {
        return Err(format!("IMDb supplied only part of {file}"));
    }
    Ok(Meter {
        total: response.content_length().filter(|n| *n > 0),
        source: ActiveReader {
            source: response,
            cancel,
        },
        stage,
        received: 0,
        report,
        last: std::time::Instant::now(),
    })
}

fn download_archive(
    http: &reqwest::blocking::Client,
    base: &str,
    dataset: &'static str,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(Progress),
    limit: u64,
) -> Result<File, String> {
    let mut file = temporary_titles(dir)
        .map_err(|err| format!("Cannot create a temporary IMDb file in the data folder ({err})"))?;
    let mut stream = compressed_stream(http, base, dataset, cancel, Some(progress))?;
    let too_large = || format!("IMDb's {dataset} exceeds the temporary file size limit");
    if stream.total.is_some_and(|len| len > limit) {
        return Err(too_large());
    }
    // Bound the actual write even when the server supplies no length.
    let copied = io::copy(&mut stream.by_ref().take(limit), &mut file)
        .map_err(|err| format!("Cannot save IMDb's temporary data ({err})"))?;
    if copied == limit && stream.read(&mut [0]).map_err(|err| err.to_string())? != 0 {
        return Err(too_large());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("IMDb download cancelled".into());
    }
    if stream.total.is_some_and(|len| len != copied) {
        return Err(format!("IMDb supplied only part of {dataset}"));
    }
    Ok(file)
}

// The open handle is the only way to replay the download. No path is
// reopened, replaced or kept after cancellation, errors or normal exit.
#[cfg(any(unix, windows))]
fn temporary_titles(dir: &Path) -> io::Result<File> {
    use std::sync::atomic::AtomicUsize;
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut options = File::options();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    for _ in 0..32 {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            ".kinochest-titles-{}-{sequence}.tmp",
            std::process::id()
        ));
        let file = match options.open(&path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        #[cfg(unix)]
        std::fs::remove_file(path)?;
        return Ok(file);
    }
    Err(io::Error::other("Could not reserve a temporary title file"))
}

#[cfg(not(any(unix, windows)))]
fn temporary_titles(_: &Path) -> io::Result<File> {
    Err(io::Error::other(
        "Temporary title files are unavailable on this platform",
    ))
}

// The decoder and its progress/cancellation checks stay on the reader thread.
// Both limits apply even for an archive full of empty or maximum-size rows.
const TSV_BYTES: usize = 1 << 20;
const TSV_ROWS: usize = 32 * 1024;
const MAX_LINE: usize = 4096;

struct Rows<'a, const N: usize> {
    bytes: &'a [u8],
    ends: &'a [usize],
}

impl<'a, const N: usize> Rows<'a, N> {
    // Only useful rows leave a worker. A usable row outside the local request
    // still establishes that the archive contains data. Borrow fields from
    // this window only and apply observations on the caller in source order.
    fn parse<T: Send>(
        &self,
        inspect: impl Fn([&'a [u8]; N], &mut Vec<T>) -> bool + Sync,
    ) -> (bool, Vec<Vec<T>>) {
        let count = self.ends.len() - 1;
        // Numeric rows are much cheaper than multi-column title comparisons.
        // Let the shared pool choose the actual width on every window,
        // before allocating output buffers. A busy pool needs only one.
        let width = count / if N < 9 { 8192 } else { 2048 };
        let parts = parallel::map_ranges(count, width, |range| {
            let mut good = false;
            // Ratings and episode streams normally keep every row. Only
            // a small fraction of titles matter for most libraries.
            let mut out = Vec::with_capacity(if N < 9 { range.len() } else { 0 });
            for i in range {
                let line = trim_line(&self.bytes[self.ends[i]..self.ends[i + 1]]);
                let mut parts = line.split(|b| *b == b'\t');
                let fields = std::array::from_fn(|_| parts.next().unwrap_or_default());
                if parts.next().is_none() {
                    good |= inspect(fields, &mut out);
                }
            }
            (good, out)
        });
        let usable = parts.iter().any(|(good, _)| *good);
        (usable, parts.into_iter().map(|(_, rows)| rows).collect())
    }
}

fn trim_line(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Bound each decompressed row before allocation. Validate the header before
/// reading ahead and require at least one well-formed global row.
fn batches<const N: usize>(
    mut reader: impl BufRead,
    header: &[u8],
    mut visit: impl FnMut(Rows<'_, N>) -> bool,
) -> io::Result<()> {
    debug_assert_eq!(header.split(|b| *b == b'\t').count(), N);
    let mut bytes = Vec::with_capacity(128);
    let mut ends = vec![0];
    let mut need_header = true;
    let mut saw_data = false;
    loop {
        let read = (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if read > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IMDb TSV row too long",
            ));
        }
        if read == 0 && ends.len() == 1 {
            break;
        }
        if need_header {
            if trim_line(&bytes) != header {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected IMDb TSV columns",
                ));
            }
            need_header = false;
            bytes.clear();
            continue;
        }
        if read != 0 {
            ends.push(bytes.len());
            if ends.len() <= TSV_ROWS && bytes.len() < TSV_BYTES {
                continue;
            }
        }
        saw_data |= visit(Rows {
            bytes: &bytes,
            ends: &ends,
        });
        if read == 0 {
            break;
        }
        bytes.clear();
        ends.truncate(1);
    }
    if !saw_data {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IMDb dataset contained no usable rows",
        ));
    }
    Ok(())
}

pub(crate) fn valid_title_id(id: &str) -> bool {
    title_number(id.as_bytes()).is_some()
}

/// Only canonical IMDb title IDs can be used to annotate a record automatically.
fn title_number(id: &[u8]) -> Option<u64> {
    let digits = id.strip_prefix(b"tt")?;
    if !(7..=10).contains(&digits.len()) || (digits.len() > 7 && digits[0] == b'0') {
        return None;
    }
    // Ten decimal digits fit in a u64. Validate while decoding so the
    // workers don't scan every field again as UTF-8 and then as an integer.
    let number = digits.iter().try_fold(0u64, |number, &digit| {
        digit
            .is_ascii_digit()
            .then(|| number * 10 + u64::from(digit - b'0'))
    })?;
    (number > 0).then_some(number)
}

pub(crate) fn title_id(number: u64) -> String {
    format!("tt{number:07}")
}

/// A whole number written in digits alone (not IMDb's `\N`, which it writes for none).
fn plain_number(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u32, |number, &digit| {
        if !digit.is_ascii_digit() {
            return None;
        }
        number.checked_mul(10)?.checked_add(u32::from(digit - b'0'))
    })
}

/// IMDb ratings range from 1.0 to 10.0. Both the TSV and OMDb use tenths.
pub(crate) fn tenths_of(rating: &[u8]) -> Option<u8> {
    let (whole, tenth) = match rating.iter().position(|&byte| byte == b'.') {
        Some(dot) if dot + 2 == rating.len() => (&rating[..dot], &rating[dot + 1..]),
        Some(_) => return None,
        None => (rating, &b"0"[..]),
    };
    let tenths = plain_number(whole)?
        .checked_mul(10)?
        .checked_add(plain_number(tenth)?)?;
    u8::try_from(tenths)
        .ok()
        .filter(|tenths| (10..=100).contains(tenths))
}

#[cfg(test)]
mod redirect_tests;

#[cfg(test)]
mod tests {
    mod search;

    use super::*;
    use crate::Core::{
        models::{ExtendedDetails, FileFingerprint},
        omdb, resources,
        test_server::{self, serve_bytes},
    };
    use search::{
        SEARCH_FILM, SearchFixture, TV_SHOW, numbered_only, search_library, spelling_fixture_for,
        spelling_library,
    };
    use std::io::Write;

    const RATINGS: &str = "tconst\taverageRating\tnumVotes\n\
        tt0100090\t5.9\t428\n\
        tt10009001\t6.0\t19\n\
        tt10009002\t6.1\t17\n\
        tt41492493\t6.6\t781\n\
        tt50370577\t7.1\t35\n\
        tt50384055\t6.9\t79\n\
        tt0111161\t9.3\t3100000\n";

    const EPISODES: &str = "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n\
        tt10009001\ttt0100090\t1\t1\n\
        tt10009002\ttt0100090\t1\t2\n\
        tt50384055\ttt41492493\t1\t1\n\
        tt50370577\ttt41492493\t1\t3\n\
        tt9999901\ttt41492493\t\\N\t\\N\n\
        tt7777701\ttt0000099\t1\t1\n";

    fn gzipped(text: &str) -> Vec<u8> {
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        out.write_all(text.as_bytes()).unwrap();
        out.finish().unwrap()
    }

    fn movie(imdb_id: &str, rating: &str, rated: u64) -> AxonCatalogRecord {
        AxonCatalogRecord::Movie {
            title: "A Movie".into(),
            year: "2024".into(),
            imdb_id: imdb_id.into(),
            imdb_url: String::new(),
            raw_filename: "a.mkv".into(),
            file_path: "/lib/a.mkv".into(),
            watched: false,
            fingerprint: FileFingerprint::default(),
            details: ExtendedDetails {
                imdb_rating: rating.into(),
                ..Default::default()
            },
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            tmdb_id: String::new(),
            omdb_pending: false,
            imdb_rated_unix_secs: rated,
            collection: String::new(),
            collection_tmdb_id: String::new(),
            collection_checked_unix_secs: 0,
            scores_checked_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn episode(
        series: &str,
        season: Option<u32>,
        number: u32,
        imdb_id: &str,
        stamps: (u64, u64),
    ) -> AxonCatalogRecord {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name: "A Show".into(),
            year_display: "2026".into(),
            series_imdb_id: series.into(),
            series_imdb_url: String::new(),
            episode_name: format!("Episode {number}"),
            season_number: season,
            episode_number: number,
            episode_imdb_id: imdb_id.into(),
            episode_imdb_url: String::new(),
            raw_filename: "e.mkv".into(),
            file_path: "/lib/e.mkv".into(),
            watched: false,
            fingerprint: FileFingerprint::default(),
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
            imdb_rated_unix_secs: stamps.0,
            imdb_listed_unix_secs: stamps.1,
            added_unix_secs: 0,
        }
    }

    fn catalog(records: Vec<(&str, AxonCatalogRecord)>) -> AxonDirectoryCatalog {
        AxonDirectoryCatalog {
            series_links: Default::default(),
            root_identity: String::new(),
            library_root: "/lib".into(),
            entries: records
                .into_iter()
                .map(|(key, record)| (key.to_string(), record))
                .collect(),
        }
    }

    const NOW: u64 = 1_796_400_000;
    const DAY: u64 = 24 * 60 * 60;

    // The 20 December release of the IMDb datasets listed both finales,
    // but only the first six episodes had scores. OMDb responses and
    // scores below are synthetic. No account or live network is used.
    const FINALE_SERIES: &str = "tt10946316";
    const FINALE_7: &str = "tt37991307";
    const FINALE_8: &str = "tt37991305";
    const SEASON_REPLY: &str = r#"{"Response":"True","Season":"2","seriesID":"tt10946316","Episodes":[
        {"Episode":"6","imdbID":"tt37991308","imdbRating":"5.0"},
        {"Episode":"7","imdbID":"tt37991307","imdbRating":"8.1"},
        {"Episode":"8","imdbID":"tt37991305","imdbRating":"8.2"}]}"#;

    fn final_pair() -> AxonDirectoryCatalog {
        let mut rows = catalog(vec![
            (
                "six",
                episode(FINALE_SERIES, Some(2), 6, "tt37991308", (NOW, NOW)),
            ),
            (
                "seven",
                episode(FINALE_SERIES, Some(2), 7, FINALE_7, (NOW, NOW)),
            ),
            (
                "eight",
                episode(FINALE_SERIES, Some(2), 8, FINALE_8, (NOW, NOW)),
            ),
        ]);
        for row in rows.entries.values_mut() {
            row.set_series_imdb_rating("9.5");
        }
        rows
    }

    fn finale_search(
        rows: &AxonDirectoryCatalog,
        scope: SearchScope,
        client: Option<&mut omdb::OmdbClient>,
        scores: &str,
    ) -> SearchResults {
        let fixture = SearchFixture::new();
        let dir = &fixture.0;
        let eps = "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n\
            tt37991305\ttt10946316\t2\t8\n\
            tt37991307\ttt10946316\t2\t7\n\
            tt37991308\ttt10946316\t2\t6\n";
        let names = "tt37991305\ttvEpisode\tThe Other Side\tThe Other Side\t0\t2026\t\\N\t53\tDrama\n\
            tt37991307\ttvEpisode\tBreak On Through\tBreak On Through\t0\t2026\t\\N\t48\tDrama\n\
            tt37991308\ttvEpisode\tHinge\tHinge\t0\t2026\t\\N\t43\tDrama\n";
        let daily = format!("tconst\taverageRating\tnumVotes\ntt37991308\t7.6\t113\n{scores}");
        let titles = format!("{}\n{names}", std::str::from_utf8(HEADER).unwrap());
        for (name, text) in [
            (EPISODES_FILE, eps),
            (RATINGS_FILE, daily.as_str()),
            (BASICS, titles.as_str()),
        ] {
            std::fs::write(dir.join(name), gzipped(text)).unwrap();
        }
        missing::collect(
            rows,
            scope,
            NOW + 60,
            &AtomicBool::new(false),
            &BTreeMap::new(),
            Source::Directory(dir.clone()),
            client,
        )
        .unwrap()
    }

    fn test_omdb(base: &str) -> omdb::OmdbClient {
        omdb::OmdbClient::with_endpoint("test".into(), None, format!("{base}/"), true)
    }

    #[test]
    fn finale_pair_uses_one_season_request_for_two_scores_without_touching_imdb_or_watched() {
        for scope in [SearchScope::Episodes, SearchScope::Both] {
            let (base, seen) =
                test_server::serve(vec![("GET", "Season=2", 200, SEASON_REPLY.into())]);
            let mut rows = final_pair();
            let mut copy = rows.entries["seven"].clone();
            if let AxonCatalogRecord::TvSeriesEpisode { file_path, .. } = &mut copy {
                *file_path = "/lib/second copy.mkv".into();
            }
            rows.entries.insert("seven-copy".into(), copy);
            let result = finale_search(&rows, scope, Some(&mut test_omdb(&base)), "");
            rows.entries.get_mut("eight").unwrap().set_watched(true);
            assert_eq!(apply_missing(&mut rows, &result.episodes).len(), 4);
            assert!(rows.entries["eight"].is_watched());
            for (key, score) in [
                ("six", "7.6"),
                ("seven", "8.1"),
                ("seven-copy", "8.1"),
                ("eight", "8.2"),
            ] {
                let row = &rows.entries[key];
                assert_eq!(row.details().imdb_rating, score);
                assert_eq!(row.series_imdb_rating(), "9.5");
                assert!(!row.missing_episode_rating());
                assert!(result.episodes.notes().reason(key, row).is_none());
            }
            assert!(result.ratings.unwrap().of(FINALE_8).is_none());
            let requests = seen.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].target.contains("i=tt10946316"));
            assert!(!requests[0].target.contains("mkv"));
        }
    }

    #[test]
    fn finale_detail_supplements_a_blank_season_row_and_a_title_match_uses_the_imdb_slot() {
        let mut rows = final_pair();
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            episode_imdb_id,
            ..
        } = rows.entries.get_mut("seven").unwrap()
        {
            episode_imdb_id.clear();
            *episode_name = "Break On Through".into();
        }
        let detail = r#"{"Response":"True","Type":"episode","Title":"The Other Side",
            "Season":"2","Episode":"8","seriesID":"tt10946316",
            "imdbID":"tt37991305","imdbRating":"7.9"}"#;
        let (base, seen) = test_server::serve(vec![
            ("GET", "Season=2", 200, SEASON_REPLY.replace("8.2", "N/A")),
            ("GET", "i=tt37991305", 200, detail.into()),
        ]);
        let result = finale_search(
            &rows,
            SearchScope::Episodes,
            Some(&mut test_omdb(&base)),
            "",
        );
        assert_eq!(apply_missing(&mut rows, &result.episodes).len(), 3);
        assert_eq!(rating_id(&rows.entries["seven"]), FINALE_7);
        assert_eq!(rows.entries["seven"].details().imdb_rating, "8.1");
        assert_eq!(rows.entries["eight"].details().imdb_rating, "7.9");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn finale_pair_waits_for_the_daily_file_without_a_key_and_prefers_it_once_published() {
        let mut rows = final_pair();
        let result = finale_search(&rows, SearchScope::Episodes, None, "");
        assert_eq!(apply_missing(&mut rows, &result.episodes), ["six"]);
        for key in ["seven", "eight"] {
            assert_eq!(
                result.episodes.notes().reason(key, &rows.entries[key]),
                Some("No score in IMDb data")
            );
        }
        let (base, seen) = test_server::serve(vec![]);
        let result = finale_search(
            &rows,
            SearchScope::Episodes,
            Some(&mut test_omdb(&base)),
            "tt37991307\t6.9\t30\ntt37991305\t7.4\t31\n",
        );
        assert_eq!(apply_missing(&mut rows, &result.episodes).len(), 2);
        assert_eq!(rows.entries["seven"].details().imdb_rating, "6.9");
        assert_eq!(rows.entries["eight"].details().imdb_rating, "7.4");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn finale_pair_rejects_unrelated_scores_and_quota_failures_preserve_the_daily_answers() {
        for (season, count) in [
            (
                SEASON_REPLY
                    .replace(FINALE_7, "tt99999991")
                    .replace(FINALE_8, "tt99999992"),
                3,
            ),
            (
                r#"{"Response":"False","Error":"Request limit reached!"}"#.into(),
                1,
            ),
        ] {
            let wrong_parent = r#"{"Response":"True","Type":"episode","Title":"Other",
                "seriesID":"tt9000001","imdbID":"tt37991307","imdbRating":"9.3"}"#;
            let series = r#"{"Response":"True","Type":"series","Title":"The Institute",
                "imdbID":"tt37991305","imdbRating":"9.4"}"#;
            let (base, seen) = test_server::serve(vec![
                ("GET", "Season=2", 200, season),
                ("GET", "i=tt37991307", 200, wrong_parent.into()),
                ("GET", "i=tt37991305", 200, series.into()),
            ]);
            let mut rows = final_pair();
            let result = finale_search(
                &rows,
                SearchScope::Episodes,
                Some(&mut test_omdb(&base)),
                "",
            );
            assert_eq!(apply_missing(&mut rows, &result.episodes), ["six"]);
            assert!(rows.entries["seven"].missing_episode_rating());
            assert!(rows.entries["eight"].missing_episode_rating());
            assert_eq!(seen.lock().unwrap().len(), count);
        }
    }

    #[test]
    fn an_unnumbered_episode_uses_its_own_verified_detail_to_find_the_season_score() {
        let fixture = SearchFixture::new();
        let detail = r#"{"Response":"True","Type":"episode","Title":"The Other Side",
            "Season":"2","Episode":"8","seriesID":"tt10946316",
            "imdbID":"tt37991305","imdbRating":"N/A"}"#;
        for (position, response, season, calls, expected) in [
            ("\\N\t\\N", detail.into(), SEASON_REPLY.into(), 2, "8.2"),
            ("2\t\\N", detail.into(), SEASON_REPLY.into(), 2, "8.2"),
            ("\\N\t8", detail.into(), SEASON_REPLY.into(), 2, "8.2"),
            ("1\t\\N", detail.into(), SEASON_REPLY.into(), 1, ""),
            ("\\N\t7", detail.into(), SEASON_REPLY.into(), 1, ""),
            (
                "\\N\t\\N",
                detail.replace(FINALE_SERIES, "tt9000001"),
                SEASON_REPLY.into(),
                1,
                "",
            ),
            (
                "\\N\t\\N",
                detail.into(),
                SEASON_REPLY.replace(FINALE_8, "tt9000001"),
                2,
                "",
            ),
            (
                "\\N\t\\N",
                detail.replace("N/A", "7.9"),
                SEASON_REPLY.into(),
                1,
                "7.9",
            ),
        ] {
            let input = format!(
                "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n{FINALE_8}\t{FINALE_SERIES}\t{position}\n"
            );
            std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&input)).unwrap();
            let (base, seen) = crate::Core::test_server::serve(vec![
                ("GET", "i=tt37991305", 200, response),
                ("GET", "Season=2", 200, season),
            ]);
            // The file follows a different order from the saved page.
            let row = episode(FINALE_SERIES, Some(1), 3, FINALE_8, (NOW, NOW));
            let mut library = catalog(vec![("episode", row.clone())]);
            let found = missing::collect(
                &library,
                SearchScope::Episodes,
                NOW + 1,
                &AtomicBool::new(false),
                &BTreeMap::new(),
                Source::Directory(fixture.0.clone()),
                Some(&mut test_omdb(&base)),
            )
            .unwrap();
            let changed = apply_missing(&mut library, &found.episodes);
            let mut after = row;
            if !expected.is_empty() {
                after.set_title_imdb_rating(expected);
                after.set_imdb_rated_unix_secs(NOW + 1);
            }
            assert_eq!(
                changed.len(),
                usize::from(!expected.is_empty()),
                "{position}"
            );
            assert_eq!(library.entries["episode"], after, "{position}");
            let requests = seen.lock().unwrap();
            assert_eq!(requests.len(), calls, "{position}");
            if calls == 2 {
                assert!(requests[1].target.contains("i=tt10946316"));
                assert!(requests[1].target.contains("Season=2"));
            }
        }
    }

    #[test]
    fn finale_pair_keeps_cached_scores_when_the_detail_request_hits_the_quota() {
        let (base, seen) = test_server::serve(vec![
            ("GET", "Season=2", 200, SEASON_REPLY.replace("8.2", "N/A")),
            (
                "GET",
                "i=tt37991305",
                200,
                r#"{"Response":"False","Error":"Request limit reached!"}"#.into(),
            ),
        ]);
        let mut rows = final_pair();
        let result = finale_search(
            &rows,
            SearchScope::Episodes,
            Some(&mut test_omdb(&base)),
            "",
        );
        assert_eq!(apply_missing(&mut rows, &result.episodes).len(), 2);
        assert_eq!(rows.entries["six"].details().imdb_rating, "7.6");
        assert_eq!(rows.entries["seven"].details().imdb_rating, "8.1");
        assert!(rows.entries["eight"].missing_episode_rating());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn finale_pair_checks_a_discovered_parent_before_using_omdb() {
        let fixture = SearchFixture::new();
        let (base, seen) = test_server::serve(vec![("GET", "Season=2", 200, SEASON_REPLY.into())]);
        let mut client = test_omdb(&base);
        let mut rows = catalog(vec![(
            "seven",
            episode("", Some(2), 7, FINALE_7, (NOW, NOW)),
        )]);
        let listed = "tt37991307\ttt10946316\t2\t7\n";
        let other = "tt39000000\ttt10946316\t2\t7\n";
        for entries in [
            format!("{other}{listed}"),
            format!("{listed}{other}"),
            listed.into(),
        ] {
            let input = format!("tconst\tparentTconst\tseasonNumber\tepisodeNumber\n{entries}");
            std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&input)).unwrap();
            let result = missing::collect(
                &rows,
                SearchScope::Episodes,
                NOW + 60,
                &AtomicBool::new(false),
                &BTreeMap::new(),
                Source::Directory(fixture.0.clone()),
                Some(&mut client),
            )
            .unwrap();
            if entries == listed {
                assert_eq!(apply_missing(&mut rows, &result.episodes), ["seven"]);
                assert_eq!(rows.entries["seven"].details().imdb_rating, "8.1");
                assert_eq!(seen.lock().unwrap().len(), 1);
            } else {
                assert!(seen.lock().unwrap().is_empty());
                assert!(apply_missing(&mut rows, &result.episodes).is_empty());
                assert_eq!(
                    result
                        .episodes
                        .notes()
                        .reason("seven", &rows.entries["seven"]),
                    Some("Episode link conflict")
                );
            }
        }
    }

    fn missing_episode(name: &str, number: u32, id: &str) -> AxonCatalogRecord {
        let mut record = episode("tt41492493", Some(1), number, id, (NOW - 2, NOW - 2));
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            episode_tvdb_id,
            series_imdb_rating,
            manual_match,
            ..
        } = &mut record
        {
            *episode_name = name.into();
            *episode_tvdb_id = number.to_string();
            *series_imdb_rating = "8.2".into();
            *manual_match = true;
        }
        record
    }

    const MISSING_ROWS: &str = "tt50384055\ttvEpisode\tOther Name\tOther Name\t0\t2024\t\\N\t21\tDrama\n\
        tt50370577\ttvEpisode\tFirst Light!\tThe Sunrise\t0\t2024\t\\N\t21\tDrama\n";

    fn missing_fixture(catalog: &AxonDirectoryCatalog, rows: Option<&str>) -> MissingRatings {
        let dir = std::env::temp_dir().join(format!(
            "kinochest-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(EPISODES_FILE), gzipped(EPISODES)).unwrap();
        std::fs::write(dir.join(RATINGS_FILE), gzipped(RATINGS)).unwrap();
        if let Some(rows) = rows {
            let text = format!(
                "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n{rows}"
            );
            std::fs::write(dir.join("title.basics.tsv.gz"), gzipped(&text)).unwrap();
        }
        let result = find_missing_in(catalog, NOW, &AtomicBool::new(false), &dir);
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap()
    }

    #[test]
    fn an_episode_listed_in_an_unrequested_series_is_ambiguous_in_either_order() {
        for id in ["tt50384058", "tt9000000000"] {
            let wanted = format!("{id}\ttt41492493\t1\t2\n");
            let other = format!("{id}\ttt41492494\t\\N\t\\N\n");
            for pair in [[&wanted, &other], [&other, &wanted]] {
                let input = format!("{EPISODES}{}{}", pair[0], pair[1]);
                let listings = read_listings(input.as_bytes(), &HashSet::from([41492493])).unwrap();
                assert!(listed_episode(&listings[&41492493], Some(1), 2).is_err());
                assert_eq!(
                    listed_episode(&listings[&41492493], Some(1), 3)
                        .unwrap()
                        .as_deref(),
                    Some("tt50370577")
                );
            }
        }
    }

    #[test]
    fn missing_reasons_distinguish_identity_failures_from_a_verified_page_without_a_score() {
        let library = catalog(vec![
            (
                "no score",
                missing_episode("Unknown listing", 4, "tt9999901"),
            ),
            ("unlisted", missing_episode("Absent", 5, "tt8888877")),
            ("disputed", missing_episode("Wrong series", 6, "tt10009002")),
            ("unverified", missing_episode("Unverified title", 7, "")),
            ("found", missing_episode("First Light", 3, "tt50370577")),
        ]);
        let found = missing_fixture(&library, Some(MISSING_ROWS));
        for (key, note) in [
            ("no score", Some("No score in IMDb data")),
            ("unlisted", Some("Episode not listed")),
            ("disputed", Some("Episode link conflict")),
            ("unverified", Some("Title not verified")),
            ("found", None),
        ] {
            assert_eq!(
                found.notes().reason(key, &library.entries[key]),
                note,
                "{key}"
            );
        }
        let mut current = library.entries["no score"].clone();
        current.set_imdb_rated_unix_secs(NOW);
        current.set_imdb_listed_unix_secs(NOW);
        current.set_watched(true);
        current.set_series_imdb_rating("7.7");
        assert_eq!(
            found.notes().reason("no score", &current),
            Some("No score in IMDb data")
        );
        current.set_manual_match(false);
        assert_eq!(found.notes().reason("no score", &current), None);
    }

    #[test]
    fn a_conflicting_number_is_not_reported_as_an_absent_episode() {
        let mut catalog = catalog(vec![
            ("conflict", episode("tt41492493", Some(1), 1, "", (0, 0))),
            ("absent", episode("tt41492493", Some(1), 2, "", (0, 0))),
        ]);
        let dir = std::env::temp_dir().join(format!("kinochest-reason-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(EPISODES_FILE),
            gzipped(&format!("{EPISODES}tt8333388\ttt41492493\t1\t1\n")),
        )
        .unwrap();
        let found = find_missing_in(&catalog, NOW, &AtomicBool::new(false), &dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(apply_missing(&mut catalog, &found).is_empty());
        assert_eq!(
            found
                .notes()
                .reason("conflict", &catalog.entries["conflict"]),
            Some("Episode link conflict")
        );
        assert_eq!(
            found.notes().reason("absent", &catalog.entries["absent"]),
            Some("Episode not listed")
        );
    }

    #[test]
    fn requested_title_search_can_recover_an_out_of_order_native_episode_and_keeps_prior_scores() {
        for name in ["First Light (1)", "Sunrise"] {
            let mut rated = missing_episode("Other Name", 3, "tt50384055");
            rated.set_title_imdb_rating("9.4");
            let mut library = catalog(vec![
                ("missing", missing_episode(name, 1, "")),
                ("rated", rated.clone()),
                ("movie", movie("tt0111161", "", 0)),
            ]);
            let found = missing_fixture(&library, Some(MISSING_ROWS));
            assert_eq!(apply_missing(&mut library, &found), ["missing"]);
            let entry = &library.entries["missing"];
            assert_eq!(entry.title_imdb_id(), "tt50370577");
            assert_eq!(entry.details().imdb_rating, "7.1");
            assert_eq!(entry.series_imdb_rating(), "8.2");
            assert_eq!(entry.episode_numbers(), Some((Some(1), 1)));
            assert!(entry.is_manual_match());
            assert_eq!(library.entries["rated"], rated);
            assert_eq!(library.entries["movie"].details().imdb_rating, "");
            assert!(apply_missing(&mut library, &found).is_empty());
        }
    }

    #[test]
    fn requested_episode_search_rejects_edits_title_ties_and_conflicting_rows() {
        let mut library = catalog(vec![("one", missing_episode("First Light", 1, ""))]);
        for rows in [
            MISSING_ROWS.replace("Other Name", "First Light"),
            format!(
                "{MISSING_ROWS}tt50370577\ttvEpisode\tDifferent\tDifferent\t0\t2024\t\\N\t21\tDrama\n"
            ),
            MISSING_ROWS.replace("tvEpisode", "movie"),
        ] {
            let found = missing_fixture(&library, Some(&rows));
            assert!(apply_missing(&mut library, &found).is_empty());
        }
        let found = missing_fixture(&library, Some(MISSING_ROWS));
        library
            .entries
            .get_mut("one")
            .unwrap()
            .set_manual_match(false);
        assert!(apply_missing(&mut library, &found).is_empty());
        assert_eq!(library.entries["one"].title_imdb_id(), "");
        library
            .entries
            .insert("two".into(), missing_episode("First Light", 2, ""));
        let found = missing_fixture(&library, Some(MISSING_ROWS));
        assert!(apply_missing(&mut library, &found).is_empty());
    }

    #[test]
    fn requested_known_episode_checks_the_parent_and_needs_no_title_file() {
        let mut conflict = missing_episode("First Light", 4, "tt50370577");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_url, ..
        } = &mut conflict
        {
            *episode_imdb_url = omdb::imdb_title_url("tt50384055");
        }
        let mut library = catalog(vec![
            ("known", missing_episode("Episode 8", 8, "tt50384055")),
            (
                "other series",
                missing_episode("First Light", 1, "tt10009001"),
            ),
            ("show", missing_episode("Series", 2, "tt41492493")),
            ("conflict", conflict.clone()),
            ("generic", missing_episode("Episode 3", 3, "")),
        ]);
        let found = missing_fixture(&library, None);
        assert_eq!(apply_missing(&mut library, &found), ["known"]);
        assert_eq!(library.entries["known"].details().imdb_rating, "6.9");
        assert_eq!(library.entries["conflict"], conflict);
        assert!(
            search(
                &library,
                &BTreeMap::new(),
                SearchScope::Episodes,
                None,
                &Arc::new(AtomicBool::new(true)),
                PathBuf::new(),
                |_| {}
            )
            .is_err()
        );
    }

    #[test]
    fn invalid_or_unvoted_imdb_rows_cannot_replace_known_ratings() {
        let input = "tconst\taverageRating\tnumVotes\n\
                     tt0000001\t0.9\t9\n\
                     tt0000002\t7.9\t0\n";
        assert!(Ratings::read(input.as_bytes(), NOW).is_err());
        let input = format!("{input}tt0000003\t1.0\t1\ntt0000004\t10.0\t5\n");
        let ratings = Ratings::read(input.as_bytes(), NOW).unwrap();
        assert_eq!(ratings.of("tt0000001"), None);
        assert_eq!(ratings.of("tt0000002"), None);
        assert_eq!(ratings.of("tt0000003").as_deref(), Some("1.0"));
        assert_eq!(ratings.of("tt0000004").as_deref(), Some("10.0"));
    }

    #[test]
    fn numeric_tsv_fields_reject_non_digits_at_every_offset_and_preserve_full_ranges() {
        let valid = *b"tt3999999999";
        assert_eq!(plain_number(&valid[2..]), Some(3_999_999_999));
        for i in 2..valid.len() {
            for bad in [0, b'/', b':', b'+', b'-', 0xff] {
                let mut raw = valid;
                raw[i] = bad;
                assert_eq!(title_number(&raw), None);
                assert_eq!(plain_number(&raw[2..]), None);
            }
        }
        assert_eq!(title_number(b"tt9999999999"), Some(9_999_999_999));
        assert_eq!(title_number(b"tt0000000"), None);
        assert_eq!(title_number(b"tt0000001"), Some(1));
        assert_eq!(title_number(b"tt00000001"), None);
        assert_eq!(plain_number(b""), None);
        assert_eq!(plain_number(b"0004294967295"), Some(u32::MAX));
        assert_eq!(plain_number(b"0004294967296"), None);
    }

    #[test]
    fn short_series_share_episode_windows_without_sharing_their_disputes() {
        let count = (parallel::ROW_BATCH / 8 + 3) as u64;
        let mut input = String::from("tconst\tparentTconst\tseasonNumber\tepisodeNumber\n");
        let series: HashSet<_> = (1_000_000..1_000_000 + count).collect();
        for i in 0..count {
            let parent = 1_000_000 + i;
            for n in 1..=8 {
                let id = match (i, n) {
                    (1, 3) => 67_108_863,
                    (2, 4) => 67_108_864,
                    (_, 8) if i == count - 1 => 1,
                    _ => 8 * i + n,
                };
                input.push_str(&format!("tt{id:07}\ttt{parent}\t1\t{n}\n"));
            }
        }
        // The two external claims straddle the bitmap and sparse set.
        // The first and last shows also claim the same episode page.
        input.push_str("tt67108863\ttt8000001\t1\t1\ntt8000002\ttt67108864\t1\t1\n");
        let result = read_listings(input.as_bytes(), &series).unwrap();
        assert_eq!(result.len(), count as usize);
        for i in 0..count {
            let listing = &result[&(1_000_000 + i)];
            let expected = match i {
                1 => HashSet::from([67_108_863]),
                2 => HashSet::from([67_108_864]),
                _ if i == 0 || i == count - 1 => HashSet::from([1]),
                _ => HashSet::new(),
            };
            assert_eq!(listing.disputed, expected);
            assert_eq!(listing.rows.len(), 8);
            assert_eq!(listing.rows[1], (1, 2, 8 * i + 2));
            assert!(listing.index.get().is_none());
        }
    }

    #[test]
    fn packed_ratings_preserve_full_title_numbers_and_score_boundaries() {
        let data = b"tconst\taverageRating\tnumVotes\n\
                     tt9999999999\t10.0\t1\n\
                     tt4294967297\t7.4\t3\n\
                     tt0000001\t1.0\t2\n\
                     tt9999999998\t8.9\t4\n\
                     tt10000000000\t5.0\t1\n\
                     tt9999999999\t10\t7";
        let ratings = Ratings::read(&data[..], NOW).unwrap();
        assert_eq!(std::mem::size_of_val(&*ratings.titles), 4 * 8);
        for (id, score) in [
            (1, 10),
            (4_294_967_297, 74),
            (9_999_999_998, 89),
            (9_999_999_999, 100),
        ] {
            assert_eq!(ratings.score_tenths(id), Some(score));
        }
        assert_eq!(ratings.of("tt9999999999").as_deref(), Some("10.0"));
        for absent in [0, 10_000_000_000, (1_u64 << 56) + 1, u64::MAX] {
            assert_eq!(ratings.by_number(absent), None);
        }
        // Already sorted by both ID and score, but still contradictory.
        let conflict = b"tconst\taverageRating\tnumVotes\n\
                         tt9999999999\t1.0\t1\ntt9999999999\t10.0\t2";
        let err = Ratings::read(&conflict[..], NOW).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("conflicting"));
    }

    #[test]
    fn tsv_output_buffers_follow_the_worker_limit_and_keep_source_order() {
        let _activity = resources::activity();
        let mut input = String::from("a\tb\tc\n");
        for i in 0..TSV_ROWS + 37 {
            input.push_str(&format!("{i}\t1\t2\r\n"));
        }
        let mut lengths = Vec::new();
        let mut observed = Vec::new();
        batches::<3>(input.as_bytes(), b"a\tb\tc", |rows| {
            let (usable, parts) = rows.parse(|[id, _, _], out| {
                out.push(plain_number(id).unwrap());
                true
            });
            lengths.push(parts.len());
            observed.extend(parts.into_iter().flatten());
            usable
        })
        .unwrap();
        assert_eq!(lengths.len(), 2);
        // One full window requests up to four readers with four pieces each.
        // The short tail never needs a helper.
        assert!((1..=16).contains(&lengths[0]));
        assert_eq!(lengths[1], 1);
        assert!(observed.into_iter().eq(0..(TSV_ROWS + 37) as u32));
    }

    #[test]
    fn streamed_windows_keep_episode_order_and_late_disputes() {
        let mut input = "tconst\tparentTconst\tseasonNumber\tepisodeNumber\r\n".to_owned();
        let mut expected = Vec::new();
        for i in 1..=TSV_ROWS + 19 {
            // A malformed row must neither shift later numbers nor reach the observer.
            let extra = i % 137 == 0;
            let suffix = if extra { "\textra" } else { "" };
            input.push_str(&format!("tt{i:07}\ttt9000000\t1\t{i}{suffix}\r\n"));
            if !extra {
                expected.push((1, i as u32, i as u64));
            }
        }
        input.push_str("tt0000001\ttt9000001\t\\N\t\\N");
        let mut seen = Vec::new();
        let owner = std::thread::current().id();
        let listings = read_listings_with(
            BufReader::with_capacity(113, input.as_bytes()),
            &[9000000].into(),
            |id, _, _, _| {
                assert_eq!(std::thread::current().id(), owner);
                seen.push(id);
                false
            },
        )
        .unwrap();
        assert_eq!(seen.pop(), Some(1));
        assert!(seen.into_iter().eq(expected.iter().map(|r| r.2)));
        assert_eq!(listings[&9000000].rows, expected);
        assert_eq!(listings[&9000000].disputed, [1].into());
    }

    #[test]
    fn late_errors_and_cancellation_invalidate_earlier_windows() {
        let ratings = format!("{RATINGS}{}", "tt0000001\t7.5\t3\n".repeat(TSV_ROWS));
        let bad = format!("{ratings}tt0000001\t8.0\t3");
        assert!(
            Ratings::read(bad.as_bytes(), NOW)
                .unwrap_err()
                .to_string()
                .contains("conflicting")
        );
        let long = format!("{bad}\n{}", "x".repeat(MAX_LINE + 1));
        assert_eq!(
            Ratings::read(long.as_bytes(), NOW).unwrap_err().to_string(),
            "IMDb TSV row too long"
        );

        let cancel = AtomicBool::new(false);
        let reader = BufReader::new(ActiveReader {
            source: ratings.as_bytes(),
            cancel: &cancel,
        });
        let mut windows = 0;
        let result = batches::<3>(reader, b"tconst\taverageRating\tnumVotes", |rows| {
            windows += 1;
            assert_eq!(rows.ends.len() - 1, TSV_ROWS);
            cancel.store(true, Ordering::Relaxed);
            true
        });
        assert_eq!(windows, 1);
        assert!(result.unwrap_err().to_string().contains("cancel"));
    }

    #[test]
    fn title_windows_reject_conflicting_names_and_keep_rare_requested_ids() {
        let filler = "tt1234567\ttvEpisode\tAn unrelated title\tOther\t0\t2021\t\\N\t25\tDrama\n";
        let header = std::str::from_utf8(HEADER).unwrap();
        let input = format!(
            "{header}\n{MISSING_ROWS}{}tt50384055\ttvEpisode\tAnother\tName\t0\t2024\t\\N\t21\tDrama",
            filler.repeat(1 + TSV_BYTES / filler.len())
        );
        let titles =
            missing::read_titles(input.as_bytes(), &[50384055, 50370577].into(), None, None)
                .unwrap();
        assert_eq!(titles.len(), 2);
        assert_eq!(titles[&50384055], None);
        assert_eq!(
            titles[&50370577],
            Some(("First Light!".into(), "The Sunrise".into()))
        );
    }

    #[test]
    fn imdbs_ratings_are_read_as_imdb_shows_them() {
        let ratings = Ratings::read(RATINGS.as_bytes(), 7).unwrap();
        assert_eq!(ratings.taken(), 7);
        assert_eq!(ratings.of("tt41492493").as_deref(), Some("6.6"));
        assert_eq!(ratings.of(" tt0100090 ").as_deref(), Some("5.9"));
        // Eight-digit IDs, and an ID out of order in the file.
        assert_eq!(ratings.of("tt50384055").as_deref(), Some("6.9"));
        assert_eq!(ratings.of("tt0111161").as_deref(), Some("9.3"));
        // What IMDb has not rated, and what is not an IMDb title ID.
        assert_eq!(ratings.of("tt0000001"), None);
        assert_eq!(ratings.of(""), None);
        assert_eq!(ratings.of("nm0000001"), None);
        // Ten out of ten, a whole number, and lines that are not ratings, with Windows' line
        // ends.
        let odd = "tconst\taverageRating\tnumVotes\r\ntt0000001\t10.0\t5\r\ntt0000002\t7\t5\r\n\
                   tt0000003\tN/A\t5\r\nnot a line\r\ntt0000004\t11.0\t5\r\n";
        let ratings = Ratings::read(odd.as_bytes(), 0).unwrap();
        assert_eq!(ratings.of("tt0000001").as_deref(), Some("10.0"));
        assert_eq!(ratings.of("tt0000002").as_deref(), Some("7.0"));
        assert_eq!(ratings.of("tt0000003"), None);
        assert_eq!(ratings.of("tt0000004"), None);
    }

    #[test]
    fn an_episodes_imdb_id_is_found_by_its_numbers_or_counted_through_the_seasons() {
        let series: HashSet<u64> = [100090, 41492493].into();
        let listings = read_listings(EPISODES.as_bytes(), &series).unwrap();
        // Only the series asked for, and only episodes IMDb numbers.
        assert_eq!(listings.len(), 2);
        assert_eq!(listings[&41492493].rows.len(), 2);
        let witch_farm = &listings[&41492493];
        assert_eq!(
            listed_episode(witch_farm, Some(1), 3).unwrap().as_deref(),
            Some("tt50370577")
        );
        assert_eq!(listed_episode(witch_farm, Some(1), 2).unwrap(), None);
        assert_eq!(listed_episode(witch_farm, Some(2), 1).unwrap(), None);
        // `Episode 2`, numbered without a season: the series' second episode.
        let other_show = &listings[&100090];
        assert_eq!(
            listed_episode(other_show, None, 2).unwrap().as_deref(),
            Some("tt10009002")
        );
        assert_eq!(listed_episode(other_show, None, 3).unwrap(), None);
        assert_eq!(listed_episode(other_show, None, 0).unwrap(), None);
        // Counted through seasons in order, each as long as its highest episode number, specials
        // left out: the eighth is season 2's third.
        let long = SeriesListing {
            rows: vec![(0, 1, 90), (1, 1, 11), (1, 5, 15), (2, 1, 21), (2, 3, 23)],
            ..Default::default()
        };
        assert_eq!(
            listed_episode(&long, None, 8).unwrap().as_deref(),
            Some("tt0000023")
        );
        assert_eq!(
            listed_episode(&long, None, 5).unwrap().as_deref(),
            Some("tt0000015")
        );
        assert_eq!(listed_episode(&long, None, 4).unwrap(), None);
        assert_eq!(listed_episode(&long, None, 9).unwrap(), None);
    }

    #[test]
    fn a_disputed_season_length_cannot_shift_later_absolute_episode_ids() {
        let with_extra = |extra| SeriesListing {
            rows: vec![(1, 1, 11), (1, 2, 12), (2, 1, 21), (2, 2, 22), extra],
            ..Default::default()
        };
        // A repeated ID at two positions or two IDs at the boundary.
        for disputed in [(1, 3, 12), (1, 2, 13)] {
            let listing = with_extra(disputed);
            assert!(listed_episode(&listing, None, 4).is_err());
            assert_eq!(
                listed_episode(&listing, None, 1).unwrap().as_deref(),
                Some("tt0000011")
            );
            assert_eq!(
                listed_episode(&listing, Some(2), 1).unwrap().as_deref(),
                Some("tt0000021")
            );
        }
        let listing = with_extra((1, 2, 12));
        assert_eq!(
            listed_episode(&listing, None, 4).unwrap().as_deref(),
            Some("tt0000022")
        );
    }

    #[test]
    fn an_episode_cannot_borrow_another_requested_series_id() {
        let series: HashSet<u64> = [100090, 41492493].into();
        let input = format!("{EPISODES}tt0100090\ttt41492493\t1\t2\n");
        assert!(read_listings(input.as_bytes(), &series).is_err());
    }

    #[test]
    fn daily_external_series_ids_cannot_identify_episodes_in_either_row_order() {
        for id in ["tt50384058", "tt9000000000"] {
            let candidate = format!("{id}\ttt41492493\t1\t2\n");
            for position in ["1\t7", "\\N\t\\N"] {
                let parent = format!("tt9990001\t{id}\t{position}\n");
                for (a, b) in [(&parent, &candidate), (&candidate, &parent)] {
                    let rows = format!("{EPISODES}{a}{b}");
                    let listings = read_listings(rows.as_bytes(), &[41492493].into()).unwrap();
                    let show = &listings[&41492493];
                    assert!(listed_episode(show, Some(1), 2).is_err());
                    assert!(listed_episode(show, None, 2).is_err());
                    assert_eq!(listed_episode(show, None, 3), Ok(Some("tt50370577".into())));
                }
            }
        }
    }

    #[test]
    fn daily_external_parent_conflict_leaves_one_episode_due_for_retry() {
        let bad = format!("{EPISODES}tt9990001\ttt50370577\t2\t4\n");
        let mut library = catalog(vec![
            ("first", numbered_only(1)),
            ("third", numbered_only(3)),
        ]);
        let mut manual = library.clone();
        let daily = mixed_numbering_daily(&library, &bad);
        let search = mixed_numbering_manual(&manual, &bad);
        apply(&mut library, &daily);
        assert_eq!(apply_missing(&mut manual, &search), ["first"]);
        for test in [&library, &manual] {
            assert_eq!(test.entries["first"].details().imdb_rating, "6.9");
            let disputed = &test.entries["third"];
            assert!(disputed.title_imdb_id().is_empty());
            assert!(disputed.details().imdb_rating.is_empty());
            assert_eq!(disputed.imdb_listed_unix_secs(), 0);
        }
        assert_eq!(library.entries["third"].series_imdb_rating(), "6.6");
        assert_eq!(
            wanted(&library, NOW).episodes,
            [("tt41492493".into(), Some(1), 3)]
        );
        let retry = mixed_numbering_daily(&library, EPISODES);
        assert_eq!(apply(&mut library, &retry), (true, vec!["third".into()]));
        assert_eq!(library.entries["third"].details().imdb_rating, "7.1");
        assert!(wanted(&library, NOW).is_empty());
    }

    #[test]
    fn daily_external_parent_conflict_also_blocks_an_unnumbered_saved_page() {
        let full = "tt50370577\ttt41492493\t1\t3\n";
        let unknown = "tt50370577\ttt41492493\t\\N\t\\N\n";
        let parent = "tt9990001\ttt50370577\t1\t1\n";
        for rows in [format!("{parent}{unknown}"), format!("{unknown}{parent}")] {
            // Neither file has a saved series. Check the episode links on
            // their own, even though there are no series to index.
            let mut library = catalog(vec![
                ("good", episode("", Some(1), 1, "tt50384055", (0, 0))),
                ("disputed", episode("", Some(1), 3, "tt50370577", (0, 0))),
            ]);
            let before = library.entries["disputed"].clone();
            let search = mixed_numbering_manual(&library, &EPISODES.replace(full, &rows));
            assert_eq!(apply_missing(&mut library, &search), ["good"]);
            assert_eq!(library.entries["disputed"], before);
            assert_eq!(library.entries["good"].details().imdb_rating, "6.9");
            let retry = mixed_numbering_manual(&library, &EPISODES.replace(full, unknown));
            assert_eq!(apply_missing(&mut library, &retry), ["disputed"]);
        }
    }

    #[test]
    fn a_shared_episode_id_cannot_establish_either_position_or_a_season_boundary() {
        let series: HashSet<u64> = [100090, 41492493].into();
        let second = "tt10009002\ttt41492493\t1\t2\n";
        let first = "tt10009002\ttt0100090\t1\t2\n";
        for order in [
            format!("{first}{second}{first}"),
            format!("{second}{first}{second}"),
        ] {
            let rows = EPISODES.replace(first, &order);
            let input = format!("{rows}tt10009003\ttt0100090\t2\t1\n");
            let listings = read_listings(input.as_bytes(), &series).unwrap();
            for listing in listings.values() {
                assert!(listed_episode(listing, Some(1), 2).is_err());
            }
            let listing = &listings[&100090];
            assert!(listed_episode(listing, None, 3).is_err());
            assert_eq!(
                listed_episode(listing, Some(2), 1).unwrap().as_deref(),
                Some("tt10009003")
            );
            assert_eq!(
                listed_episode(&listings[&41492493], None, 3)
                    .unwrap()
                    .as_deref(),
                Some("tt50370577")
            );
        }
    }

    #[test]
    fn conflicting_episode_rows_stay_due_without_delaying_other_results() {
        let first = "tt50384055\ttt41492493\t1\t1\n";
        // A single known coordinate can contradict a complete row. A later
        // repeat of the complete row must not clear that contradiction.
        for rows in [
            format!("{first}tt0000123\ttt41492493\t1\t1\n"),
            format!("{first}tt50384055\ttt41492493\t1\t4\n"),
            format!("{first}tt50384055\ttt41492493\t2\t\\N\n{first}"),
            format!("tt50384055\ttt41492493\t2\t\\N\n{first}{first}"),
            format!("{first}tt50384055\ttt41492493\t\\N\t4\n{first}"),
            format!("tt50384055\ttt41492493\t\\N\t4\n{first}{first}"),
        ] {
            let mut library = catalog(vec![
                ("uncertain", episode("tt41492493", Some(1), 1, "", (NOW, 0))),
                ("absent", episode("tt41492493", Some(1), 2, "", (NOW, 0))),
                ("known", episode("tt41492493", Some(1), 3, "", (NOW, 0))),
            ]);
            let (base, _server) = serve_bytes(vec![
                (
                    "GET",
                    "/title.episode.tsv.gz",
                    200,
                    gzipped(&EPISODES.replace(first, &rows)),
                ),
                ("GET", "/title.ratings.tsv.gz", 200, gzipped(RATINGS)),
            ]);
            let (found, problem) = collect_at(
                &base,
                true,
                &wanted(&library, NOW),
                None,
                NOW,
                &AtomicBool::new(false),
            )
            .unwrap();
            // The disputed episode still receives its series rating.
            let outcome = apply(&mut library, &found);
            let uncertain = &library.entries["uncertain"];
            assert_eq!(uncertain.title_imdb_id(), "", "{rows}");
            assert_eq!(uncertain.details().imdb_rating, "");
            assert_eq!(uncertain.series_imdb_rating(), "6.6");
            assert_eq!(uncertain.imdb_listed_unix_secs(), 0);
            assert!(problem.unwrap().contains("conflicting"));
            assert_eq!(
                outcome,
                (
                    true,
                    vec!["absent".into(), "known".into(), "uncertain".into()]
                )
            );
            assert_eq!(library.entries["known"].title_imdb_id(), "tt50370577");
            assert_eq!(library.entries["known"].details().imdb_rating, "7.1");
            assert_eq!(library.entries["absent"].imdb_listed_unix_secs(), NOW);
            assert_eq!(
                wanted(&library, NOW).episodes,
                [("tt41492493".into(), Some(1), 1)]
            );
        }
    }

    #[test]
    fn partial_episode_rows_cannot_create_or_shift_numbered_positions() {
        let series = [100090].into();
        let full = "tt10009002\ttt0100090\t1\t2\n";
        let compatible = "tt10009002\ttt0100090\t1\t\\N\n\
                          tt10009002\ttt0100090\t\\N\t\\N\n\
                          tt10009002\ttt0100090\t\\N\t2\n";
        // Two incomplete observations never constitute a numbered row.
        let extra = "tt10009004\ttt0100090\t1\t\\N\n\
                     tt10009004\ttt0100090\t\\N\t3\n\
                     tt10009003\ttt0100090\t2\t1\n";
        for rows in [format!("{full}{compatible}"), format!("{compatible}{full}")] {
            let input = format!("{}{extra}", EPISODES.replace(full, &rows));
            let listings = read_listings(input.as_bytes(), &series).unwrap();
            let listing = &listings[&100090];
            assert_eq!(
                listed_episode(listing, Some(1), 2),
                Ok(Some("tt10009002".into()))
            );
            assert_eq!(listed_episode(listing, Some(1), 3), Ok(None));
            assert_eq!(
                listed_episode(listing, None, 3),
                Ok(Some("tt10009003".into()))
            );

            // An ambiguous finale cannot establish the next season's offset.
            let input = format!("{input}tt10009002\ttt0100090\t\\N\t5\n");
            let listings = read_listings(input.as_bytes(), &series).unwrap();
            let listing = &listings[&100090];
            assert!(listed_episode(listing, None, 3).is_err());
            assert_eq!(
                listed_episode(listing, Some(2), 1),
                Ok(Some("tt10009003".into()))
            );
        }
    }

    #[test]
    fn daily_number_lookup_respects_printed_episode_numbers_and_specials() {
        for (season, number, name, due) in [
            (Some(0), 4, "Episode #0.4", true),
            (Some(1), 4, "Episode 04", true),
            (Some(1), 4, "Episode 14", false),
            (Some(1), 4, "Episode #2.4", false),
            (Some(1), 0, "", false),
            (None, 4, "Episode #1.4", false),
            (None, 4, "Episode 4", true),
        ] {
            let mut row = episode("tt41492493", season, number, "", (0, 0));
            if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
                *episode_name = name.into();
            }
            assert_eq!(episode_to_look_for(&row).is_some(), due, "{name}");
            assert!(series_rating_id(&row).is_some());
        }
    }

    #[test]
    fn placeholder_native_ids_do_not_block_an_imdb_episode_lookup() {
        let mut record = episode("tt41492493", Some(1), 1, "", (NOW, 0));
        for (tvdb, tmdb, due) in [("0", " ", true), ("", "52", false), ("54", "0", false)] {
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_tvdb_id,
                episode_tmdb_id,
                ..
            } = &mut record
            {
                *episode_tvdb_id = tvdb.into();
                *episode_tmdb_id = tmdb.into();
            }
            assert_eq!(episode_to_look_for(&record).is_some(), due);
        }
    }

    // Absolute episode 2 is S02E01 here. Both copies must keep their own
    // numbering even when the other file already has its IMDb page.
    fn mixed_numbering_library(saved: &str) -> AxonDirectoryCatalog {
        let copy = |key: &str, season, number| {
            let mut record = episode("tt41492493", season, number, "", (0, 0));
            if key == saved {
                assert!(record.set_episode_imdb_id("tt50370577"));
                record.set_title_imdb_rating("7.1");
                record.set_imdb_rated_unix_secs(NOW);
                record.set_imdb_listed_unix_secs(NOW);
            }
            record
        };
        catalog(vec![
            ("absolute", copy("absolute", None, 2)),
            ("season", copy("season", Some(2), 1)),
        ])
    }

    fn mixed_numbering_rows() -> String {
        EPISODES.replace(
            "tt50370577\ttt41492493\t1\t3\n",
            "tt50370577\ttt41492493\t2\t1\n",
        )
    }

    fn mixed_numbering_daily(library: &AxonDirectoryCatalog, rows: &str) -> Found {
        let (base, _seen) = serve_bytes(vec![
            ("GET", "/title.episode.tsv.gz", 200, gzipped(rows)),
            ("GET", "/title.ratings.tsv.gz", 200, gzipped(RATINGS)),
        ]);
        ask_at(&base, true, &wanted(library, NOW), None, NOW).unwrap()
    }

    fn mixed_numbering_manual(library: &AxonDirectoryCatalog, rows: &str) -> MissingRatings {
        let fixture = SearchFixture::new();
        std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(rows)).unwrap();
        fixture.run(library, SearchScope::Episodes).episodes
    }

    fn assert_mixed_numbering_scores(library: &AxonDirectoryCatalog, saved: &str) {
        for (key, numbers) in [("absolute", (None, 2)), ("season", (Some(2), 1))] {
            let row = &library.entries[key];
            assert_eq!(row.episode_numbers(), Some(numbers));
            assert_eq!(
                row.title_imdb_id(),
                "tt50370577",
                "{key}, already linked {saved:?}"
            );
            assert_eq!(row.details().imdb_rating, "7.1");
        }
    }

    #[test]
    fn mixed_numbering_disputed_parent_reserves_each_readable_series_slot() {
        let rows = mixed_numbering_rows();
        let mut library = mixed_numbering_library("");
        library.entries.insert("first".into(), numbered_only(1));
        let daily = mixed_numbering_daily(&library, &rows);
        let manual = mixed_numbering_manual(&library, &rows);
        for (field, page) in [
            ("tt41492493", "tt0100090"),
            ("tt0100090", "tt41492493"),
            ("bad", "tt41492493"),
            ("tt41492493", "bad"),
        ] {
            for (season, number) in [(Some(2), 1), (None, 2)] {
                let mut other = episode(field, season, number, "tt9000001", (NOW, NOW));
                if let AxonCatalogRecord::TvSeriesEpisode {
                    series_imdb_url, ..
                } = &mut other
                {
                    *series_imdb_url = format!("https://www.imdb.com/title/{page}/");
                }
                let hidden = BTreeMap::from([("other".into(), other)]);
                let mut automatic = library.clone();
                let mut requested = library.clone();
                let mut pass = DailyPass::default();
                apply_with_hidden(&mut automatic, &hidden, &daily, &mut pass);
                assert!(pass.has_conflicts(), "{field} {page} {season:?}");
                assert_eq!(
                    apply_missing_with_hidden(&mut requested, &hidden, &manual),
                    ["first"]
                );
                for result in [&automatic, &requested] {
                    for key in ["absolute", "season"] {
                        assert_eq!(result.entries[key].title_imdb_id(), "");
                        assert_eq!(result.entries[key].details().imdb_rating, "");
                    }
                    assert_eq!(result.entries["first"].details().imdb_rating, "6.9");
                }
            }
        }
    }

    #[test]
    fn daily_episode_windows_preserve_order_proofs_and_late_disputes() {
        use std::fmt::Write as _;

        let count = parallel::ROW_BATCH as u32 + 67;
        let mut input = String::from("tconst\tparentTconst\tseasonNumber\tepisodeNumber\n");
        let series = title_id(100090);
        let id = |n: u32| title_id(1000000 + u64::from(n));
        let mut requests = Vec::new();
        let mut expected = Vec::new();
        for n in (1..=count).rev() {
            writeln!(&mut input, "{}\t{series}\t1\t{n}", id(n)).unwrap();
            let asked = (series.clone(), (n % 2 == 0).then_some(1), n);
            requests.push(asked.clone());
            if n != 2 && n != count {
                expected.push((asked, Some(id(n))));
            }
        }
        // Late rows reuse one page from each validation window.
        for n in [2, count] {
            writeln!(&mut input, "{}\ttt0100091\t1\t{n}", id(n)).unwrap();
        }
        for (season, n, found) in [(Some(1), 3, Some(id(3))), (Some(2), 1, None)] {
            let asked = (series.clone(), season, n);
            requests.push(asked.clone());
            expected.push((asked, found));
        }
        let listings = read_listings(input.as_bytes(), &HashSet::from([100090])).unwrap();
        let mut found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            episodes: Vec::new(),
            listed: NOW,
            ratings: None,
        };
        assert!(
            found
                .lookup_episodes(&listings, &requests, &AtomicBool::new(false))
                .unwrap()
        );
        assert_eq!(found.episodes, expected);
        assert_eq!(found.numbering.len(), count as usize - 2);
        for (&page, proof) in &found.numbering {
            assert_eq!(proof.parent, 100090);
            assert_eq!(proof.season, 1);
            assert_eq!(proof.episode, proof.absolute);
            assert_eq!(u64::from(proof.episode) + 1000000, page);
        }

        // A fatal identity collision after the first window rejects the file.
        writeln!(&mut input, "tt0100092\t{series}\t2\t1").unwrap();
        assert!(matches!(
            read_listings(input.as_bytes(), &HashSet::from([100090, 100092])),
            Err(err) if err.kind() == io::ErrorKind::InvalidData
        ));
    }

    #[test]
    fn cancelled_daily_episode_windows_do_not_build_indexes_or_record_answers() {
        let listings = read_listings(EPISODES.as_bytes(), &HashSet::from([100090])).unwrap();
        let requests = vec![(title_id(100090), Some(1), 1); parallel::ROW_BATCH + 1];
        let mut found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            episodes: Vec::new(),
            listed: NOW,
            ratings: None,
        };
        assert!(
            found
                .lookup_episodes(&listings, &requests, &AtomicBool::new(true))
                .unwrap_err()
                .contains("cancelled")
        );
        assert!(listings[&100090].index.get().is_none());
        assert!(found.episodes.is_empty());
        assert!(found.numbering.is_empty());
    }

    #[test]
    fn mixed_numbering_large_listing_reuses_boundaries_and_rejects_overflow() {
        let listing = SeriesListing {
            rows: (1..=50u32)
                .flat_map(|s| (1..=100u32).map(move |n| (s, n, u64::from((s - 1) * 100 + n))))
                .collect(),
            ..Default::default()
        };
        let mut proofs = NumberProofs::default();
        for n in 1..=5000u32 {
            let id = u64::from(n);
            let season = (n - 1) / 100 + 1;
            let local = (n - 1) % 100 + 1;
            assert_eq!(
                listed_episode(&listing, Some(season), local),
                Ok(Some(title_id(id)))
            );
            remember_numbering(&mut proofs, &listing, 99999, id, Some(season), local);
            assert_eq!(proofs[&id].absolute, n);
            assert_eq!(counted_through(&listing, n), Ok(Some((season, local))));
        }
        let large = SeriesListing {
            rows: vec![(1, u32::MAX - 1, 11), (2, 1, 21), (2, 2, 22), (3, 1, 31)],
            ..Default::default()
        };
        assert_eq!(
            listed_episode(&large, None, u32::MAX),
            Ok(Some(title_id(21)))
        );
        let mut proofs = NumberProofs::default();
        for (s, n, id) in [(2, 1, 21), (2, 2, 22), (3, 1, 31)] {
            assert_eq!(listed_episode(&large, Some(s), n), Ok(Some(title_id(id))));
            remember_numbering(&mut proofs, &large, 99999, id, Some(s), n);
        }
        assert_eq!(proofs.len(), 1);
        assert_eq!(proofs[&21].absolute, u32::MAX);
    }

    #[test]
    fn mixed_numbering_daily_requires_both_positions_to_resolve_to_one_page() {
        for saved in ["", "season", "absolute"] {
            let mut library = mixed_numbering_library(saved);
            let found = mixed_numbering_daily(&library, &mixed_numbering_rows());
            let mut pass = DailyPass::default();
            apply_with_hidden(&mut library, &BTreeMap::new(), &found, &mut pass);
            assert_mixed_numbering_scores(&library, saved);
            assert!(!pass.has_conflicts());
            assert!(wanted(&library, NOW).is_empty());
        }
    }

    #[test]
    fn mixed_numbering_manual_requires_both_positions_to_resolve_to_one_page() {
        for saved in ["", "season", "absolute"] {
            let mut library = mixed_numbering_library(saved);
            let found = mixed_numbering_manual(&library, &mixed_numbering_rows());
            let saved_keys = apply_missing(&mut library, &found);
            assert_mixed_numbering_scores(&library, saved);
            assert_eq!(saved_keys.len(), if saved.is_empty() { 2 } else { 1 });
            assert!(apply_missing(&mut library, &found).is_empty());
        }
    }

    #[test]
    fn mixed_numbering_both_slots_and_episode_identity_remain_reserved() {
        let rows = mixed_numbering_rows();
        let library = mixed_numbering_library("");
        let daily = mixed_numbering_daily(&library, &rows);
        let manual = mixed_numbering_manual(&library, &rows);
        for (season, number, id, page) in [
            (Some(2), 1, "tt9000001", ""),
            (None, 2, "tt9000001", ""),
            (Some(1), 1, "tt50370577", ""),
            (None, 1, "tt50370577", ""),
            (Some(2), 1, "tt9000001", "tt9000002"),
            (None, 2, "tt9000001", "tt9000002"),
            (Some(3), 7, "tt9000001", "tt50370577"),
        ] {
            let mut other = episode("tt41492493", season, number, id, (NOW, NOW));
            if !page.is_empty()
                && let AxonCatalogRecord::TvSeriesEpisode {
                    episode_imdb_url, ..
                } = &mut other
            {
                *episode_imdb_url = omdb::imdb_title_url(page);
            }
            for filtered in [true, false] {
                let mut automatic = library.clone();
                let mut hidden = BTreeMap::new();
                if filtered {
                    hidden.insert("other".into(), other.clone());
                } else {
                    automatic.entries.insert("other".into(), other.clone());
                }
                let mut requested = automatic.clone();
                let mut pass = DailyPass::default();
                apply_with_hidden(&mut automatic, &hidden, &daily, &mut pass);
                assert!(pass.has_conflicts());
                assert!(apply_missing_with_hidden(&mut requested, &hidden, &manual).is_empty());
                for test in [&automatic, &requested] {
                    for key in ["absolute", "season"] {
                        assert_eq!(test.entries[key].title_imdb_id(), "");
                        assert_eq!(test.entries[key].details().imdb_rating, "");
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_numbering_does_not_bridge_disputed_boundaries_or_native_conflicts() {
        let rows = mixed_numbering_rows();
        for case in [
            "boundary",
            "native series",
            "native episode",
            "wrong number",
        ] {
            let mut library = mixed_numbering_library("absolute");
            let mut listing = rows.clone();
            match case {
                "boundary" => listing.push_str("tt9000001\ttt41492493\t1\t1\n"),
                "native series" => {
                    for (key, id) in [("absolute", "42"), ("season", "43")] {
                        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } =
                            library.entries.get_mut(key).unwrap()
                        {
                            *series_tvdb_id = id.into();
                        }
                    }
                }
                "native episode" => {
                    if let AxonCatalogRecord::TvSeriesEpisode {
                        episode_tmdb_id, ..
                    } = library.entries.get_mut("absolute").unwrap()
                    {
                        *episode_tmdb_id = "45".into();
                    }
                }
                "wrong number" => {
                    if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } =
                        library.entries.get_mut("absolute").unwrap()
                    {
                        *episode_number = 1;
                    }
                }
                _ => unreachable!(),
            }
            let daily = mixed_numbering_daily(&library, &listing);
            let manual = mixed_numbering_manual(&library, &listing);
            let mut requested = library.clone();
            apply(&mut library, &daily);
            assert!(apply_missing(&mut requested, &manual).is_empty(), "{case}");
            for test in [&library, &requested] {
                assert_eq!(test.entries["season"].title_imdb_id(), "", "{case}");
                assert_eq!(test.entries["absolute"].title_imdb_id(), "tt50370577");
            }
        }
    }

    #[test]
    fn a_saved_episode_page_wins_over_a_late_number_match_even_when_its_id_field_is_blank() {
        let mut record = episode("tt41492493", Some(1), 1, "", (0, 0));
        record.set_manual_match(true);
        let mut library = catalog(vec![("pinned", record)]);
        let pending = wanted(&library, NOW);
        assert_eq!(pending.episodes.len(), 1);
        let link = "https://m.imdb.com/title/tt50370577/?ref_=tt50384055";
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_url, ..
        } = library.entries.get_mut("pinned").unwrap()
        {
            *episode_imdb_url = link.into();
        }
        let request = wanted(&library, NOW);
        assert!(request.ratings && request.episodes.is_empty());
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: vec![(pending.episodes[0].clone(), Some("tt50384055".into()))],
            listed: NOW,
        };
        assert_eq!(apply(&mut library, &found), (true, vec!["pinned".into()]));
        let live = &library.entries["pinned"];
        assert!(live.is_manual_match());
        assert_eq!(live.title_imdb_id(), "");
        assert_eq!(live.imdb_listed_unix_secs(), 0);
        assert_eq!(live.details().imdb_rating, "7.1");
        assert_eq!(live.series_imdb_rating(), "6.6");
        assert!(
            matches!(live, AxonCatalogRecord::TvSeriesEpisode { episode_imdb_url, .. }
            if episode_imdb_url == link)
        );
        assert!(wanted(&library, NOW).is_empty());
        assert_eq!(apply(&mut library, &found), (false, vec![]));
    }

    #[test]
    fn linked_episode_ratings_do_not_accept_a_series_page_or_an_unrelated_host() {
        for (episode_url, expected) in [
            ("https://www.imdb.com/title/tt50370577/", "7.1"),
            ("https://www.imdb.com/title/tt41492493/", ""),
            ("https://m.imdb.com/title/tt0100090/", ""),
            ("https://example.org/title/tt50370577/", ""),
            ("an unrelated note tt50370577", ""),
        ] {
            let mut record = episode("tt41492493", Some(1), 1, "", (0, 0));
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_imdb_url,
                episode_tvdb_id,
                series_imdb_url,
                ..
            } = &mut record
            {
                *episode_imdb_url = episode_url.into();
                *episode_tvdb_id = "75".into();
                *series_imdb_url = omdb::imdb_title_url("tt0100090");
            }
            // The stored series ID and its page disagree. Either identity
            // rules out an episode, but neither may replace the show score.
            record.set_series_imdb_rating("8.3");
            let mut library = catalog(vec![("episode", record)]);
            let found = Found {
                numbering: NumberProofs::default(),
                future_stamps: BTreeMap::new(),
                ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
                episodes: vec![],
                listed: 0,
            };
            apply(&mut library, &found);
            let record = &library.entries["episode"];
            assert_eq!(record.details().imdb_rating, expected);
            assert_eq!(record.series_imdb_rating(), "8.3");
            assert_eq!(
                record.imdb_rated_unix_secs(),
                if expected.is_empty() { 0 } else { NOW }
            );
        }
    }

    fn series_link(series: &str, link: &str, own: &str, rated: u64) -> AxonCatalogRecord {
        let mut row = episode(series, Some(1), 1, own, (rated, NOW));
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url, ..
        } = &mut row
        {
            *series_imdb_url = link.into();
        }
        row
    }

    #[test]
    fn daily_ratings_use_a_saved_series_page_without_changing_the_import() {
        let page = "https://m.imdb.com/title/tt41492493/?ref_=tt0100090";
        let mut library = catalog(vec![("series", series_link("", page, "", 0))]);
        let due = wanted(&library, NOW);
        assert!(due.ratings && due.episodes.is_empty());
        library
            .entries
            .insert("both".into(), series_link("", page, "tt50384055", 0));
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: due.future_stamps,
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: vec![],
            listed: 0,
        };
        assert_eq!(
            apply(&mut library, &found),
            (true, vec!["both".into(), "series".into()])
        );
        for row in library.entries.values() {
            assert!(matches!(row, AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id, series_imdb_url, ..
            } if series_imdb_id.is_empty() && series_imdb_url == page));
            assert_eq!(row.series_imdb_rating(), "6.6");
            assert_eq!(row.imdb_rated_unix_secs(), NOW);
        }
        assert_eq!(library.entries["both"].details().imdb_rating, "6.9");
        assert!(library.entries["series"].details().imdb_rating.is_empty());
        assert!(wanted(&library, NOW).is_empty());
        assert_eq!(apply(&mut library, &found), (false, vec![]));
    }

    #[test]
    fn inconsistent_series_evidence_neither_schedules_nor_applies_a_show_rating() {
        for page in [
            "https://www.imdb.com/title/tt0100090/",
            "https://example.org/title/tt41492493/",
        ] {
            let mut row = series_link("tt41492493", page, "", 0);
            row.set_series_imdb_rating("8.3");
            let mut library = catalog(vec![("show", row.clone())]);
            assert!(wanted(&library, NOW).is_empty());
            let found = Found {
                numbering: NumberProofs::default(),
                future_stamps: BTreeMap::new(),
                ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
                episodes: vec![],
                listed: 0,
            };
            assert_eq!(apply(&mut library, &found), (false, vec![]));
            assert_eq!(library.entries["show"], row);
        }
    }

    #[test]
    fn a_clock_rollback_cannot_backdate_a_replaced_series_page() {
        let original = omdb::imdb_title_url("tt41492493");
        let changed = omdb::imdb_title_url("tt0100090");
        let future = NOW + DAY;
        let row = series_link("", &original, "", future);
        let mut library = catalog(vec![("changed", row.clone()), ("same", row)]);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: wanted(&library, NOW).future_stamps,
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: vec![],
            listed: 0,
        };
        let replacement = series_link("", &changed, "", future);
        library
            .entries
            .insert("changed".into(), replacement.clone());
        assert_eq!(apply(&mut library, &found), (true, vec!["same".into()]));
        assert_eq!(library.entries["changed"], replacement);
        assert_eq!(library.entries["same"].series_imdb_rating(), "6.6");
        assert_eq!(library.entries["same"].imdb_rated_unix_secs(), NOW);
    }

    #[test]
    fn a_clock_rollback_cannot_backdate_a_different_episode_page() {
        let linked = |id| {
            let mut record = episode("tt41492493", Some(1), 1, "", (NOW + DAY, 0));
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_imdb_url, ..
            } = &mut record
            {
                *episode_imdb_url = omdb::imdb_title_url(id);
            }
            record
        };
        let mut library = catalog(vec![("changed", linked("tt50384055"))]);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: wanted(&library, NOW).future_stamps,
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: vec![],
            listed: 0,
        };
        library
            .entries
            .insert("changed".into(), linked("tt50370577"));
        assert_eq!(apply(&mut library, &found), (false, vec![]));
        assert_eq!(library.entries["changed"].imdb_rated_unix_secs(), NOW + DAY);
        assert!(library.entries["changed"].details().imdb_rating.is_empty());
    }

    #[test]
    fn large_provider_plans_keep_key_order_clock_recovery_and_unique_episode_requests() {
        let _ = resources::worker_limit();
        let first = episode("tt41492493", Some(1), 3, "", (NOW - 20, 0));
        let last = episode("tt41492493", Some(1), 1, "", (NOW - 1, NOW + DAY));
        let mut library = catalog(vec![
            ("a.mkv", first.clone()),
            ("y.mkv", first),
            ("z.mkv", last),
            ("future.mkv", movie("tt0111161", "9.3", NOW + DAY)),
        ]);
        let baseline = wanted(&library, NOW);
        assert_eq!(baseline.minimum_rating_time, NOW - 1);
        assert_eq!(baseline.future_stamps.len(), 2);
        assert_eq!(baseline.episodes.len(), 2);

        // Put duplicate episodes in separate batches. Each extra film either
        // has the same valid ID or lacks one, so the daily plan cannot change.
        let mut expected = Vec::new();
        for n in (0..parallel::ROW_BATCH + 31).rev() {
            let key = format!("film-{n:05}.mkv");
            let id = if n % 173 == 0 {
                ""
            } else {
                expected.push(key.clone());
                "tt0111161"
            };
            library.entries.insert(key, movie(id, "", 0));
        }
        expected.reverse();
        expected.push("future.mkv".into());
        assert_eq!(wanted(&library, NOW), baseline);
        let scores = crate::Core::scores::wanted_at(&library, NOW);
        let collections = crate::Core::collections::wanted(&library, NOW);
        assert!(scores.iter().map(|row| &row.key).eq(&expected));
        assert!(collections.iter().map(|row| &row.key).eq(&expected));
    }

    #[test]
    fn what_is_wanted_is_what_is_due() {
        let fresh = NOW - DAY + 60;
        let stale = NOW - DAY;
        let library = catalog(vec![
            // Rated within the day; an episode OMDb gave an ID.
            ("a.mkv", movie("tt0111161", "9.3", fresh)),
            (
                "s1e1.mkv",
                episode("tt0100090", None, 1, "tt10009001", (fresh, 0)),
            ),
            // Without an IMDb ID of its own or its series': nothing to rate or look for.
            ("u.mkv", movie("", "", 0)),
            ("x.mkv", episode("", Some(1), 1, "", (0, 0))),
            // Looked for in IMDb's list within the week, and not found.
            (
                "w1.mkv",
                episode("tt41492493", Some(1), 1, "", (fresh, NOW - 6 * DAY + 120)),
            ),
        ]);
        assert!(wanted(&library, NOW).is_empty());

        // A day on, the ratings are due; a week on, the episode is looked for again.
        let wanted_later = wanted(&library, NOW + DAY);
        assert!(wanted_later.ratings);
        assert!(wanted_later.episodes.is_empty());
        let wanted_week_on = wanted(&library, NOW + 2 * DAY);
        assert_eq!(
            wanted_week_on.episodes,
            vec![("tt41492493".to_string(), Some(1), 1)]
        );

        // A new title's ratings are due at once, and a new episode without an ID is looked for
        // (each episode once); so is a title stamped later than now (the clock was put back).
        let mut library = library;
        library
            .entries
            .insert("b.mkv".into(), movie("tt0000002", "7.0", 0));
        let w3 = episode("tt41492493", Some(1), 3, "", (stale, 0));
        library.entries.insert("w3.mkv".into(), w3.clone());
        library.entries.insert("w3 again.mkv".into(), w3);
        let now = wanted(&library, NOW);
        assert!(now.ratings);
        assert_eq!(now.episodes, vec![("tt41492493".to_string(), Some(1), 3)]);
        let later_stamp = catalog(vec![("c.mkv", movie("tt0000003", "", NOW + DAY))]);
        assert!(wanted(&later_stamp, NOW).ratings);
    }

    #[test]
    fn clock_correction_never_backdates_a_replacement_or_edited_rating() {
        let future = NOW + DAY;
        let mut library = catalog(vec![
            ("changed.mkv", movie("tt0100090", "5.9", future)),
            ("edited.mkv", movie("tt0111161", "7.5", future)),
            ("same.mkv", movie("tt0111161", "7.5", future)),
        ]);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: wanted(&library, NOW).future_stamps,
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: Vec::new(),
            listed: 0,
        };
        library
            .entries
            .insert("changed.mkv".into(), movie("tt0111161", "5.9", future));
        library
            .entries
            .get_mut("edited.mkv")
            .unwrap()
            .set_title_imdb_rating("8.0");
        assert_eq!(apply(&mut library, &found), (true, vec!["same.mkv".into()]));
        for (name, expected, stamp) in [
            ("changed.mkv", "5.9", future),
            ("edited.mkv", "8.0", future),
            ("same.mkv", "9.3", NOW),
        ] {
            let record = &library.entries[name];
            assert_eq!(record.details().imdb_rating, expected);
            assert_eq!(record.imdb_rated_unix_secs(), stamp);
        }
    }

    #[test]
    fn imdbs_answers_give_ids_ratings_and_stamps() {
        let mut library = catalog(vec![
            // OMDb's stale rating, replaced; and one IMDb has not rated, kept.
            ("a.mkv", movie("tt0111161", "8.0", 0)),
            ("b.mkv", movie("tt0000002", "7.0", 0)),
            // OMDb gave no ID: IMDb's list gives it, and the ratings rate it and its series.
            ("w3.mkv", episode("tt41492493", Some(1), 3, "", (0, 0))),
            // Not in IMDb's list: stamped as looked for, rated for its series alone.
            ("w2.mkv", episode("tt41492493", Some(1), 2, "", (0, 0))),
            // OMDb gave its ID but no rating.
            (
                "s1e1.mkv",
                episode("tt0100090", None, 1, "tt10009001", (0, 0)),
            ),
            ("u.mkv", movie("", "", 0)),
        ]);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(
                Ratings::read(RATINGS.as_bytes(), NOW - 10).unwrap(),
            )),
            episodes: vec![
                (("tt41492493".into(), Some(1), 3), Some("tt50370577".into())),
                (("tt41492493".into(), Some(1), 2), None),
            ],
            listed: NOW,
        };
        let changed = ["a.mkv", "b.mkv", "s1e1.mkv", "w2.mkv", "w3.mkv"]
            .map(String::from)
            .to_vec();
        assert_eq!(apply(&mut library, &found), (true, changed.clone()));
        let entries = &library.entries;
        assert_eq!(entries["a.mkv"].details().imdb_rating, "9.3");
        assert_eq!(entries["b.mkv"].details().imdb_rating, "7.0");
        let w3 = &entries["w3.mkv"];
        assert_eq!(w3.title_imdb_id(), "tt50370577");
        assert_eq!(
            w3.episode_imdb_url_effective(),
            "https://www.imdb.com/title/tt50370577/"
        );
        assert_eq!(w3.details().imdb_rating, "7.1");
        assert_eq!(w3.series_imdb_rating(), "6.6");
        assert_eq!(
            (w3.imdb_rated_unix_secs(), w3.imdb_listed_unix_secs()),
            (NOW - 10, NOW)
        );
        let w2 = &entries["w2.mkv"];
        assert_eq!(w2.title_imdb_id(), "");
        assert_eq!(w2.details().imdb_rating, "");
        assert_eq!(w2.series_imdb_rating(), "6.6");
        assert_eq!(w2.imdb_listed_unix_secs(), NOW);
        let s1e1 = &entries["s1e1.mkv"];
        assert_eq!(s1e1.details().imdb_rating, "6.0");
        assert_eq!(s1e1.series_imdb_rating(), "5.9");
        // Nothing to rate: no stamp.
        assert_eq!(entries["u.mkv"].imdb_rated_unix_secs(), 0);
        // Nothing is due any more.
        assert!(wanted(&library, NOW).is_empty());

        // The same answers again change nothing shown; ratings taken later restamp alone.
        assert_eq!(apply(&mut library, &found), (false, Vec::new()));
        let later = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: Vec::new(),
            listed: 0,
        };
        assert_eq!(apply(&mut library, &later), (false, changed));
        // Without ratings, only the episodes looked for change.
        let listed_only = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: None,
            episodes: vec![(("tt41492493".into(), Some(1), 2), None)],
            listed: NOW + 5,
        };
        assert_eq!(
            apply(&mut library, &listed_only),
            (false, vec!["w2.mkv".into()])
        );
        assert_eq!(library.entries["w2.mkv"].imdb_listed_unix_secs(), NOW + 5);
        assert_eq!(library.entries["a.mkv"].imdb_rated_unix_secs(), NOW);
    }

    #[test]
    fn daily_batches_keep_new_ids_scores_and_stale_copies_in_catalogue_order() {
        resources::worker_limit();
        let n = parallel::ROW_BATCH + 77;
        let mut library = AxonDirectoryCatalog::default();
        let mut expected = Vec::new();
        for i in 0..n {
            let key = format!("file-{i:05}.mkv");
            let row = match i % 6 {
                0 => movie("tt0111161", "8.0", NOW),
                1 => movie("tt0111161", "9.3", NOW),
                2 => episode("tt41492493", Some(1), 3, "", (0, 0)),
                3 => episode("tt41492493", Some(1), 3, "", (NOW + 1, 0)),
                4 => episode("tt41492493", Some(1), 2, "", (0, 0)),
                _ => movie("", "", 0),
            };
            if matches!(i % 6, 0 | 2 | 4) {
                expected.push(key.clone());
            }
            library.entries.insert(key, row);
        }
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: vec![
                (("tt41492493".into(), Some(1), 3), Some("tt50370577".into())),
                (("tt41492493".into(), Some(1), 2), None),
            ],
            listed: NOW,
        };
        assert_eq!(apply(&mut library, &found), (true, expected));
        for (i, row) in library.entries.values().enumerate() {
            match i % 6 {
                0 | 1 => assert_eq!(row.details().imdb_rating, "9.3"),
                2 => {
                    assert_eq!(row.title_imdb_id(), "tt50370577");
                    assert_eq!(row.details().imdb_rating, "7.1");
                    assert_eq!(row.series_imdb_rating(), "6.6");
                    assert_eq!(row.imdb_listed_unix_secs(), NOW);
                }
                3 => {
                    assert_eq!(row.imdb_rated_unix_secs(), NOW + 1);
                    assert!(row.title_imdb_id().is_empty());
                    assert_eq!(row.imdb_listed_unix_secs(), 0);
                }
                4 => {
                    assert!(row.title_imdb_id().is_empty());
                    assert_eq!(row.imdb_listed_unix_secs(), NOW);
                    assert_eq!(row.series_imdb_rating(), "6.6");
                }
                _ => assert_eq!(row.imdb_rated_unix_secs(), 0),
            }
        }
        assert_eq!(apply(&mut library, &found), (false, Vec::new()));
    }

    #[test]
    fn a_late_hidden_claim_blocks_one_page_across_all_daily_windows() {
        resources::worker_limit();
        let mut library = AxonDirectoryCatalog::default();
        let row = episode("tt41492493", Some(1), 3, "", (0, 0));
        for i in 0..(parallel::ROW_BATCH + 1) {
            library.entries.insert(format!("copy-{i}"), row.clone());
        }
        let hidden = BTreeMap::from([(
            "clip".into(),
            episode("tt0100090", Some(1), 7, "tt50370577", (0, 0)),
        )]);
        let asked = ("tt41492493".into(), Some(1), 3);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: None,
            episodes: vec![(asked.clone(), Some("tt50370577".into()))],
            listed: NOW,
        };
        let mut pass = DailyPass::default();
        assert_eq!(
            apply_with_hidden(&mut library, &hidden, &found, &mut pass),
            (false, Vec::new())
        );
        assert!(pass.has_conflicts());
        assert!(pass.wanted(&library, NOW).episodes.is_empty());
        assert_eq!(wanted(&library, NOW).episodes, [asked]);
        assert!(library.entries.values().all(|copy| copy == &row));
    }

    #[test]
    fn newer_listing_edits_are_saved_even_when_the_ratings_table_is_stale() {
        let mut library = catalog(vec![
            (
                "identified",
                episode("tt41492493", Some(1), 3, "", (NOW, NOW)),
            ),
            ("listed", episode("tt41492493", Some(1), 2, "", (NOW, 0))),
            ("untouched", movie("tt0111161", "8.0", NOW)),
        ]);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(
                Ratings::read(RATINGS.as_bytes(), NOW - 1).unwrap(),
            )),
            episodes: vec![
                (("tt41492493".into(), Some(1), 3), Some("tt50370577".into())),
                (("tt41492493".into(), Some(1), 2), None),
            ],
            listed: NOW,
        };
        // The ID changes without a listing timestamp change. The next row only changes its timestamp.
        assert_eq!(
            apply(&mut library, &found),
            (true, vec!["identified".into(), "listed".into()])
        );
        assert_eq!(library.entries["identified"].title_imdb_id(), "tt50370577");
        assert_eq!(library.entries["identified"].imdb_rated_unix_secs(), 0);
        assert_eq!(library.entries["listed"].imdb_listed_unix_secs(), NOW);
        assert_eq!(apply(&mut library, &found), (false, Vec::new()));
    }

    #[test]
    fn daily_replay_cannot_erase_a_newer_rating_through_an_older_listing() {
        let mut library = catalog(vec![
            ("copy", numbered_only(3)),
            ("newer", numbered_only(3)),
        ]);
        let late = mixed_numbering_daily(&library, EPISODES);
        let row = library.entries.get_mut("newer").unwrap();
        row.set_imdb_rated_unix_secs(NOW + 1);
        row.set_series_imdb_rating("8.4");
        let saved = row.clone();
        let mut pass = DailyPass::default();
        for _ in 0..2 {
            apply_with_hidden(&mut library, &BTreeMap::new(), &late, &mut pass);
        }
        assert_eq!(library.entries["newer"].series_imdb_rating(), "8.4");
        assert_eq!(library.entries["newer"], saved);
        assert_eq!(library.entries["copy"].details().imdb_rating, "7.1");
        assert!(!pass.has_conflicts());
        let pending = pass.wanted(&library, NOW + 2);
        assert_eq!(pending.episodes, [("tt41492493".into(), Some(1), 3)]);
        let (base, seen) = serve_bytes(vec![
            ("GET", "/title.episode.tsv.gz", 200, gzipped(EPISODES)),
            (
                "GET",
                "/title.ratings.tsv.gz",
                200,
                gzipped(&RATINGS.replace("6.6", "8.4")),
            ),
        ]);
        let fresh = ask_at(&base, true, &pending, late.ratings.clone(), NOW + 2).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        apply(&mut library, &fresh);
        for row in library.entries.values() {
            assert_eq!(row.title_imdb_id(), "tt50370577");
            assert_eq!(row.details().imdb_rating, "7.1");
            assert_eq!(row.series_imdb_rating(), "8.4");
            assert_eq!(row.imdb_rated_unix_secs(), NOW + 2);
        }
        assert!(wanted(&library, NOW + 2).is_empty());
        assert_eq!(apply(&mut library, &late), (false, Vec::new()));
    }

    #[test]
    fn daily_replay_stale_copy_cannot_reserve_the_current_copys_slot() {
        let mut library = catalog(vec![
            ("current", numbered_only(3)),
            ("stale", numbered_only(3)),
        ]);
        let mut late = mixed_numbering_daily(&library, EPISODES);
        late.ratings = None;
        for (key, native) in [("current", "90"), ("stale", "91")] {
            if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } =
                library.entries.get_mut(key).unwrap()
            {
                *series_tvdb_id = native.into();
            }
        }
        library
            .entries
            .get_mut("stale")
            .unwrap()
            .set_imdb_rated_unix_secs(NOW + 1);
        let mut pass = DailyPass::default();
        apply_with_hidden(&mut library, &BTreeMap::new(), &late, &mut pass);
        assert!(!pass.has_conflicts());
        assert_eq!(library.entries["current"].title_imdb_id(), "tt50370577");
        assert_eq!(library.entries["current"].imdb_listed_unix_secs(), NOW);
        assert_eq!(library.entries["stale"].imdb_rated_unix_secs(), NOW + 1);
        assert!(library.entries["stale"].title_imdb_id().is_empty());
    }

    #[test]
    fn daily_replay_clock_correction_only_restamps_the_original_copy() {
        let mut row = numbered_only(3);
        row.set_imdb_rated_unix_secs(NOW + DAY);
        let mut library = catalog(vec![("edited", row.clone()), ("same", row)]);
        let reply = mixed_numbering_daily(&library, EPISODES);
        let edited = library.entries.get_mut("edited").unwrap();
        edited.set_series_imdb_rating("8.4");
        let before = edited.clone();
        assert_eq!(apply(&mut library, &reply), (true, vec!["same".into()]));
        assert_eq!(apply(&mut library, &reply), (false, Vec::new()));
        assert_eq!(library.entries["edited"], before);
        assert_eq!(library.entries["same"].imdb_rated_unix_secs(), NOW);
        assert_eq!(library.entries["same"].details().imdb_rating, "7.1");
    }

    #[test]
    fn a_rating_edit_without_a_new_timestamp_saves_only_the_changed_video() {
        let mut library = catalog(vec![
            ("changed", movie("tt0111161", "8.0", NOW)),
            ("same", movie("tt0111161", "9.3", NOW)),
        ]);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: Vec::new(),
            listed: 0,
        };
        assert_eq!(apply(&mut library, &found), (true, vec!["changed".into()]));
        assert_eq!(apply(&mut library, &found), (false, Vec::new()));
    }

    #[test]
    fn a_new_episode_id_gets_rated_even_when_the_session_table_predates_the_series_rating() {
        let mut library = catalog(vec![(
            "episode.mkv",
            episode("tt41492493", Some(1), 3, "", (NOW - 1, 0)),
        )]);
        let standing = Arc::new(Ratings::read(RATINGS.as_bytes(), NOW - 2).unwrap());
        let request = wanted(&library, NOW);
        assert!(!request.ratings);
        let (base, seen) = serve_bytes(vec![
            ("GET", "/title.episode.tsv.gz", 200, gzipped(EPISODES)),
            ("GET", "/title.ratings.tsv.gz", 200, gzipped(RATINGS)),
        ]);
        let found = ask_at(&base, true, &request, Some(standing), NOW).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(
            apply(&mut library, &found),
            (true, vec!["episode.mkv".into()])
        );
        let record = &library.entries["episode.mkv"];
        assert_eq!(record.title_imdb_id(), "tt50370577");
        assert_eq!(record.details().imdb_rating, "7.1");
        assert_eq!(record.imdb_rated_unix_secs(), NOW);
        assert!(wanted(&library, NOW).is_empty());
    }

    #[test]
    fn imdbs_files_are_downloaded_only_as_needed() {
        let wanted_all = Wanted {
            minimum_rating_time: 0,
            future_stamps: BTreeMap::new(),
            ratings: true,
            episodes: vec![
                ("tt41492493".into(), Some(1), 3),
                ("tt41492493".into(), Some(1), 2),
            ],
        };
        let (base, seen) = serve_bytes(vec![
            ("GET", "/title.episode.tsv.gz", 200, gzipped(EPISODES)),
            ("GET", "/title.ratings.tsv.gz", 200, gzipped(RATINGS)),
        ]);
        let found = ask_at(&base, true, &wanted_all, None, NOW).unwrap();
        assert_eq!(
            found.episodes,
            vec![
                (("tt41492493".into(), Some(1), 3), Some("tt50370577".into())),
                (("tt41492493".into(), Some(1), 2), None),
            ]
        );
        assert_eq!(found.listed, NOW);
        let ratings = found.ratings.expect("ratings were wanted");
        assert_eq!(ratings.of("tt41492493").as_deref(), Some("6.6"));
        assert_eq!(ratings.taken(), NOW);
        assert_eq!(seen.lock().unwrap().len(), 2);

        // Ratings taken less than a day before serve again: nothing is downloaded.
        let (base, seen) = serve_bytes(Vec::new());
        let ratings_only = Wanted {
            minimum_rating_time: 0,
            future_stamps: BTreeMap::new(),
            ratings: true,
            episodes: Vec::new(),
        };
        let found = ask_at(
            &base,
            true,
            &ratings_only,
            Some(ratings.clone()),
            NOW + DAY - 1,
        )
        .unwrap();
        assert!(Arc::ptr_eq(found.ratings.as_ref().unwrap(), &ratings));
        assert!(found.episodes.is_empty() && found.listed == 0);
        assert!(seen.lock().unwrap().is_empty());
        // A day on, they are downloaded again.
        let (base, seen) = serve_bytes(vec![(
            "GET",
            "/title.ratings.tsv.gz",
            200,
            gzipped(RATINGS),
        )]);
        let found = ask_at(&base, true, &ratings_only, Some(ratings), NOW + DAY).unwrap();
        assert_eq!(found.ratings.unwrap().taken(), NOW + DAY);
        assert_eq!(seen.lock().unwrap().len(), 1);

        // Episodes looked for and none found, with no ratings due: the list alone.
        let (base, seen) = serve_bytes(vec![(
            "GET",
            "/title.episode.tsv.gz",
            200,
            gzipped(EPISODES),
        )]);
        let episodes_only = Wanted {
            minimum_rating_time: 0,
            future_stamps: BTreeMap::new(),
            ratings: false,
            episodes: vec![("tt41492493".into(), Some(4), 1)],
        };
        let found = ask_at(&base, true, &episodes_only, None, NOW).unwrap();
        assert!(found.ratings.is_none());
        assert_eq!(
            found.episodes,
            vec![(("tt41492493".into(), Some(4), 1), None)]
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_file_that_cannot_be_taken_says_why() {
        let ratings_only = Wanted {
            minimum_rating_time: 0,
            future_stamps: BTreeMap::new(),
            ratings: true,
            episodes: Vec::new(),
        };
        let (base, _server_base) = serve_bytes(Vec::new());
        let err = ask_at(&base, true, &ratings_only, None, NOW).unwrap_err();
        assert!(
            err.contains("HTTP 404") && err.contains("title.ratings.tsv.gz"),
            "{err}"
        );
        let (base, _server_base) = serve_bytes(vec![(
            "GET",
            "/title.ratings.tsv.gz",
            200,
            b"not gzip at all".to_vec(),
        )]);
        let err = ask_at(&base, true, &ratings_only, None, NOW).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
        let err = ask_at("http://127.0.0.1:9", true, &ratings_only, None, NOW).unwrap_err();
        assert!(!err.is_empty(), "{err}");
    }
    #[test]
    fn daily_check_uses_a_saved_movie_page_without_overwriting_a_conflicting_match() {
        let mut from_page = movie("", "", 0);
        let mut conflict = movie("tt10009001", "8.4", 0);
        for record in [&mut from_page, &mut conflict] {
            if let AxonCatalogRecord::Movie { imdb_url, .. } = record {
                *imdb_url = omdb::imdb_title_url("tt10009002");
            }
        }
        let mut library = catalog(vec![("page", from_page), ("conflict", conflict.clone())]);
        assert!(wanted(&library, NOW).ratings);
        let found = Found {
            numbering: NumberProofs::default(),
            future_stamps: BTreeMap::new(),
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            episodes: vec![],
            listed: 0,
        };
        assert_eq!(apply(&mut library, &found), (true, vec!["page".into()]));
        assert_eq!(library.entries["page"].details().imdb_rating, "6.1");
        assert_eq!(library.entries["page"].title_imdb_id(), "");
        assert_eq!(library.entries["conflict"], conflict);
        assert!(wanted(&library, NOW).is_empty());
    }

    #[test]
    fn daily_number_lookup_requires_consistent_series_and_no_saved_episode_identity() {
        let mut record = episode("", Some(1), 2, "", (0, 0));
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url, ..
        } = &mut record
        {
            *series_imdb_url = omdb::imdb_title_url("tt0100090");
        }
        assert_eq!(
            episode_to_look_for(&record),
            Some(("tt0100090".into(), Some(1), 2))
        );
        for (series, id, page) in [
            ("tt41492493", "", ""),
            ("tt0100090", "tt0100090", ""),
            ("tt0100090", "", "https://example.org/title/tt10009002/"),
            (
                "tt0100090",
                "tt10009001",
                "https://www.imdb.com/title/tt10009002/",
            ),
        ] {
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = &mut record
            {
                *series_imdb_id = series.into();
                *episode_imdb_id = id.into();
                *episode_imdb_url = page.into();
            }
            assert_eq!(episode_to_look_for(&record), None);
            assert!(rating_id(&record).is_empty());
        }
    }

    #[test]
    fn a_saved_page_can_recover_a_score_when_imdb_has_not_numbered_the_episode() {
        let fixture = SearchFixture::new();
        std::fs::remove_file(fixture.0.join(BASICS)).unwrap();
        for position in ["\\N\t\\N", "1\t\\N", "\\N\t3"] {
            // There are no numbered rows in this snapshot. A direct page can
            // still be checked, but a number-only lookup has no safe answer.
            let rows = format!(
                "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n\
                 tt50370577\ttt41492493\t{position}\n"
            );
            std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&rows)).unwrap();
            let mut page = episode("", Some(2), 9, "", (0, 0));
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_imdb_url, ..
            } = &mut page
            {
                *episode_imdb_url = omdb::imdb_title_url("tt50370577");
            }
            let mut library = catalog(vec![
                ("approved", missing_episode("First Light", 9, "tt50370577")),
                ("page", page),
                ("unverified", numbered_only(3)),
            ]);
            let mut expected = library.entries.clone();
            for key in ["approved", "page"] {
                let row = expected.get_mut(key).unwrap();
                row.set_title_imdb_rating("7.1");
                row.set_imdb_rated_unix_secs(NOW);
            }
            let result = fixture.run(&library, SearchScope::Both);
            assert!(result.television.is_empty());
            assert_eq!(
                apply_missing(&mut library, &result.episodes),
                ["approved", "page"]
            );
            assert_eq!(library.entries, expected);
            library.entries.remove("unverified");
            let next = fixture.run(&library, SearchScope::Both);
            assert!(next.television.is_empty() && next.ratings.is_none());
        }
    }

    #[test]
    fn saved_page_rows_accept_compatible_unknowns_in_either_order() {
        let fixture = SearchFixture::new();
        std::fs::remove_file(fixture.0.join(BASICS)).unwrap();
        let full = "tt50370577\ttt41492493\t1\t3\n";
        for partial in ["1\t\\N", "\\N\t3", "\\N\t\\N"] {
            let extra = format!("tt50370577\ttt41492493\t{partial}\n");
            for rows in [format!("{extra}{full}"), format!("{full}{extra}")] {
                let input = EPISODES.replace(full, &rows);
                std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&input)).unwrap();
                let mut library = catalog(vec![
                    ("pinned", missing_episode("First Light", 3, "tt50370577")),
                    ("number", numbered_only(3)),
                ]);
                let mut pinned = library.entries["pinned"].clone();
                pinned.set_title_imdb_rating("7.1");
                pinned.set_imdb_rated_unix_secs(NOW);
                let found = fixture.run(&library, SearchScope::Episodes);
                assert_eq!(
                    apply_missing(&mut library, &found.episodes),
                    ["number", "pinned"],
                    "{rows}"
                );
                assert_eq!(library.entries["pinned"], pinned);
                assert_eq!(library.entries["number"].title_imdb_id(), "tt50370577");
                assert_eq!(library.entries["number"].details().imdb_rating, "7.1");
                assert!(apply_missing(&mut library, &found.episodes).is_empty());
                assert!(
                    fixture
                        .run(&library, SearchScope::Episodes)
                        .ratings
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn saved_page_rows_do_not_invent_a_position_from_two_partial_rows() {
        let fixture = SearchFixture::new();
        let full = "tt50370577\ttt41492493\t1\t3\n";
        let season = "tt50370577\ttt41492493\t1\t\\N\n";
        let number = "tt50370577\ttt41492493\t\\N\t3\n";
        for rows in [format!("{season}{number}"), format!("{number}{season}")] {
            let input = EPISODES.replace(full, &rows);
            std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&input)).unwrap();
            let mut library = catalog(vec![
                ("pinned", missing_episode("First Light", 3, "tt50370577")),
                ("number", numbered_only(3)),
            ]);
            // An existing page identifies its own score without confirming
            // either a new link or a numbered position for another file.
            let found = fixture.run(&library, SearchScope::Episodes);
            assert_eq!(
                apply_missing(&mut library, &found.episodes),
                ["pinned"],
                "{rows}"
            );
            assert_eq!(library.entries["pinned"].details().imdb_rating, "7.1");
            assert_eq!(library.entries["number"], numbered_only(3));
        }
    }

    #[test]
    fn saved_page_rows_keep_conflicts_local_and_allow_a_corrected_retry() {
        let fixture = SearchFixture::new();
        let full = "tt50370577\ttt41492493\t1\t3\n";
        for partial in ["2\t\\N", "\\N\t4"] {
            let bad = format!("tt50370577\ttt41492493\t{partial}\n");
            for rows in [format!("{bad}{full}{full}"), format!("{full}{bad}{full}")] {
                let input = EPISODES.replace(full, &rows);
                std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&input)).unwrap();
                let mut library = catalog(vec![
                    ("pinned", missing_episode("First Light", 3, "tt50370577")),
                    ("other", missing_episode("Other Name", 1, "tt50384055")),
                ]);
                let before = library.entries["pinned"].clone();
                let found = fixture.run(&library, SearchScope::Episodes);
                assert_eq!(apply_missing(&mut library, &found.episodes), ["other"]);
                assert_eq!(library.entries["pinned"], before);
                assert_eq!(library.entries["other"].details().imdb_rating, "6.9");
                let corrected = format!("{EPISODES}tt50370577\ttt41492493\t1\t\\N\n");
                std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&corrected)).unwrap();
                let retry = fixture.run(&library, SearchScope::Episodes);
                assert_eq!(apply_missing(&mut library, &retry.episodes), ["pinned"]);
                assert_eq!(library.entries["pinned"].details().imdb_rating, "7.1");
                assert!(apply_missing(&mut library, &retry.episodes).is_empty());
            }
        }
    }

    #[test]
    fn a_second_parent_outside_the_library_invalidates_only_the_disputed_episode_page() {
        let fixture = SearchFixture::new();
        for position in ["2\t4", "\\N\t\\N"] {
            let rows = format!("{EPISODES}tt50370577\ttt0100090\t{position}\n");
            std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&rows)).unwrap();
            let mut library = catalog(vec![
                ("disputed", missing_episode("First Light", 3, "tt50370577")),
                ("verified", missing_episode("Other Name", 1, "tt50384055")),
            ]);
            let disputed = library.entries["disputed"].clone();
            let result = fixture.run(&library, SearchScope::Episodes);
            assert_eq!(apply_missing(&mut library, &result.episodes), ["verified"]);
            assert_eq!(library.entries["disputed"], disputed);
            assert_eq!(library.entries["verified"].details().imdb_rating, "6.9");
        }
    }

    #[test]
    fn two_requested_parents_dispute_one_episode_without_losing_film_or_other_scores() {
        let fixture = SearchFixture::new();
        for position in ["2\t4", "\\N\t\\N"] {
            let rows = format!("{EPISODES}tt50384055\ttt0100090\t{position}\n");
            std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&rows)).unwrap();
            let mut library = search_library();
            library.entries.insert("number".into(), numbered_only(1));
            library.entries.insert(
                "saved".into(),
                episode("tt41492493", Some(1), 1, "tt50384055", (0, 0)),
            );
            library.entries.insert(
                "other".into(),
                episode("tt0100090", Some(1), 2, "tt10009002", (0, 0)),
            );
            let before = library.entries.clone();
            let found = fixture.run(&library, SearchScope::Both);
            assert_eq!(found.movies.len(), 1);
            assert_eq!(found.movies[0].key, "film");
            assert_eq!(
                apply_missing(&mut library, &found.episodes),
                ["episode", "other"]
            );
            assert_eq!(library.entries["episode"].details().imdb_rating, "7.1");
            assert_eq!(library.entries["other"].details().imdb_rating, "6.1");
            for key in ["number", "saved"] {
                assert_eq!(library.entries[key], before[key]);
            }
        }
    }

    #[test]
    fn a_series_end_year_does_not_erase_earlier_approvals_on_a_repeat_search() {
        let alias = TV_SHOW.replace(
            "\tFirst Light\tFirst Light\t",
            "\tMorning Sky\tFirst Light\t",
        );
        let first = spelling_fixture_for(&alias, "", false);
        let mut library = spelling_library();
        let found = first.run(&library, SearchScope::Unmatched);
        for pick in found.television.iter().filter(|p| p.key != "three") {
            let saved = pick.accepted(&library, NOW).unwrap();
            library.entries.insert(pick.key.clone(), saved);
        }
        let before = library.clone();
        let ended = alias.replace("\t2024\t\\N\t", "\t2024\t2026\t");
        let second = spelling_fixture_for(&ended, "", false);
        for scope in [SearchScope::Unmatched, SearchScope::Both] {
            let result = second.run(&library, scope);
            assert_eq!(result.television.len(), 1);
            let remaining = &result.television[0];
            assert_eq!(remaining.key, "three");
            assert!(remaining.title().contains("2024 - 2026"));
            assert_eq!(
                remaining
                    .accepted(&library, NOW + DAY)
                    .unwrap()
                    .title_imdb_id(),
                "tt9800024103"
            );
            assert!(apply_missing(&mut library, &result.episodes).is_empty());
            assert_eq!(library, before);
        }
    }

    #[test]
    fn one_title_download_replays_all_members_and_leaves_no_file() {
        let fixture = SearchFixture::new();
        let original = std::fs::read(fixture.0.join(BASICS)).unwrap();
        let mut bytes = gzipped(MISSING_ROWS);
        bytes.extend(gzipped(SEARCH_FILM));
        let len = bytes.len() as u64;
        let (base, server) = serve_bytes(vec![("GET", BASICS, 200, bytes)]);
        let cancel = AtomicBool::new(false);
        let last = std::cell::Cell::new(None);
        let mut file = download_archive(
            &client(true).unwrap(),
            &base,
            BASICS,
            &fixture.0,
            &cancel,
            &|p| last.set(Some((p.stage, p.received, p.total))),
            len,
        )
        .unwrap();
        assert_eq!(last.get(), Some(("Titles", len, Some(len))));
        assert_eq!(file.metadata().unwrap().len(), len);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata().unwrap();
            assert_eq!(meta.mode() & 0o077, 0);
            assert_eq!(meta.nlink(), 0);
        }
        let progress = std::rc::Rc::new(std::cell::Cell::new(None));
        let measured = progress.clone();
        let source = Source::Public(
            client(true).unwrap(),
            Box::new(move |p| {
                measured.set(Some((p.stage, p.received, p.total)));
            }),
            fixture.0.join("catalogue"),
        );
        for stage in ["Series", "Episodes"] {
            let rows = source
                .read_replay(BASICS, stage, &mut file, &cancel, |reader| {
                    let mut data = String::new();
                    reader.read_to_string(&mut data)?;
                    Ok(data)
                })
                .unwrap();
            assert_eq!(rows, format!("{MISSING_ROWS}{SEARCH_FILM}"));
            assert_eq!(progress.get(), Some((stage, len, Some(len))));
        }
        drop(file);
        assert_eq!(server.lock().unwrap().len(), 1);
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 3);
        assert_eq!(std::fs::read(fixture.0.join(BASICS)).unwrap(), original);
    }

    #[test]
    fn failed_or_cancelled_title_downloads_release_the_temporary_file() {
        let fixture = SearchFixture::new();
        let http = client(true).unwrap();
        let cancel = AtomicBool::new(false);
        let bytes = gzipped(MISSING_ROWS);
        let (base, _server) = serve_bytes(vec![
            ("GET", BASICS, 206, bytes.clone()),
            ("GET", BASICS, 200, bytes.clone()),
            ("GET", BASICS, 200, bytes),
        ]);
        let download = |limit| {
            download_archive(
                &http,
                &base,
                BASICS,
                &fixture.0,
                &cancel,
                &|p| {
                    if p.received > 0 {
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
                limit,
            )
        };
        assert!(download(MAX_REPLAY_ARCHIVE).unwrap_err().contains("206"));
        assert!(download(1).unwrap_err().contains("size limit"));
        assert!(download(MAX_REPLAY_ARCHIVE).unwrap_err().contains("cancel"));
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 3);
    }

    #[test]
    fn title_replay_rejects_truncated_final_member_and_cancellation() {
        let fixture = SearchFixture::new();
        let cancel = AtomicBool::new(false);
        let mut bytes = gzipped(SEARCH_FILM);
        bytes.extend(gzipped(MISSING_ROWS));
        bytes.pop();
        std::fs::write(fixture.0.join(BASICS), bytes).unwrap();
        let source = Source::Directory(fixture.0.clone());
        let mut file = source.replayable(BASICS, &cancel).unwrap();
        let result = source.read_replay(BASICS, "Checking titles", &mut file, &cancel, |reader| {
            reader.read_line(&mut String::new())
        });
        assert!(result.unwrap_err().contains("could not be read"));
        let result = source.read_replay(BASICS, "Checking titles", &mut file, &cancel, |reader| {
            cancel.store(true, Ordering::Relaxed);
            reader.read_line(&mut String::new())
        });
        assert!(result.unwrap_err().contains("cancel"));
        assert!(source.replayable(BASICS, &cancel).is_err());
    }
}
