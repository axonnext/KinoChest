//! Episode numbers and identities, recovered from what the rest of the season agrees on.
use super::*;

pub(super) const MAX_SEASON: usize = 1000;

// Reconcile a closed permutation only. One filename alone cannot establish
// whether the file or the provider used a different order.
pub(super) fn episode_cycles<'a>(
    catalog: &'a AxonDirectoryCatalog,
    displaced: &BTreeMap<&String, &AxonCatalogRecord>,
    recovered: &BTreeMap<String, u64>,
    scan: &ScanResult,
    retained_sources: &HashSet<&str>,
) -> Vec<Vec<(&'a String, &'a String)>> {
    if scan.cancelled || scan.walk_incomplete {
        return Vec::new();
    }
    let mut groups = BTreeMap::<_, Option<Vec<_>>>::new();
    parallel::select(
        catalog.entries.iter(),
        128,
        |(key, saved)| {
            // A repeat lookup may omit the IMDb series link. Only displaced
            // rows with the same verified TVDb show and no conflicting series
            // identity can use the saved parent here.
            let record = displaced.get(key).copied().unwrap_or(saved);
            let AxonCatalogRecord::TvSeriesEpisode {
                series_tvdb_id,
                season_number: Some(season),
                episode_tvdb_id,
                ..
            } = record
            else {
                return None;
            };
            let (Some(parent), Some(show)) = (
                series_identity(saved)
                    .flatten()
                    .or_else(|| recovered.get(key).copied()),
                models::native_id(series_tvdb_id),
            ) else {
                return None;
            };
            // Seeing the name during the walk is not proof that this is still
            // the right file. A deferred or failed exchange keeps its original
            // records until every member can be verified.
            let eligible = scan.seen_keys.contains(key)
                && !scan.is_protected(key)
                && !scan.deferred_replacements.contains_key(key)
                && !retained_sources.contains(key.as_str())
                && !record.is_manual_match()
                && episode_identity(record, Some(parent)).is_some()
                && models::native_id(episode_tvdb_id).is_some();
            Some(((parent, show, *season), (key, record, eligible)))
        },
        |(group, row)| {
            // Drop all references on overflow. Leave a marker so a late
            // row cannot start a new, apparently unambiguous season.
            let slot = groups.entry(group).or_insert_with(|| Some(Vec::new()));
            if let Some(rows) = slot {
                if rows.len() == MAX_SEASON {
                    *slot = None;
                } else {
                    rows.push(row);
                }
            }
        },
    );

    // A cycle needs at least two eligible files. All other rows in such
    // a season still count as possible conflicts, including manual matches.
    let mut ready = groups
        .into_values()
        .flatten()
        .filter(|rows| rows.iter().filter(|row| row.2).nth(1).is_some())
        .peekable();
    let mut cycles = Vec::new();
    let mut batch = Vec::new();
    let mut spans = Vec::new();
    while let Some(first) = ready.next() {
        // Keep a season together, but charge it by file count. Even short
        // seasons can share workers for the expensive filename parsing.
        spans.push((0, first.len()));
        batch.extend(first);
        while let Some(next) =
            ready.next_if(|group| batch.len() + group.len() <= parallel::ROW_BATCH)
        {
            spans.push((batch.len(), batch.len() + next.len()));
            batch.extend(next);
        }
        let labels = parallel::map(&batch, |&(key, record, eligible)| {
            let AxonCatalogRecord::TvSeriesEpisode {
                episode_name,
                raw_filename,
                season_number: Some(season),
                episode_number,
                ..
            } = record
            else {
                unreachable!("grouped only numbered seasons")
            };
            let label = episode_label(raw_filename, *season, *episode_number);
            (key, episode_name.as_str(), label, eligible)
        });
        batch.clear();
        parallel::project(
            spans.drain(..),
            32,
            |(start, end)| {
                let rows = &labels[start..end];
                let mut cycles = Vec::new();
                // Index the whole title once. A longer, different title can start
                // with every word of a shorter one. Duplicate stems are ambiguous.
                let stem = |title: &str| omdb::comparable_title(lookup::episode_stem(title));
                let mut sources = BTreeMap::new();
                for &(key, title, _, eligible) in rows {
                    sources
                        .entry(stem(title))
                        .and_modify(|hit| *hit = None)
                        .or_insert(Some((key, title, eligible)));
                }
                let mut edges = BTreeMap::new();
                let mut counts = BTreeMap::new();
                for (key, _, label, eligible) in rows {
                    let Some(label) = label else { continue };
                    let Some(Some((source, title, ok))) = sources.get(&stem(label)) else {
                        continue;
                    };
                    if !lookup::same_season_title(title, label) {
                        continue;
                    }
                    *counts.entry(*source).or_insert(0) += 1;
                    if *eligible && *ok && key != source {
                        edges.insert(*key, *source);
                    }
                }
                while let Some((&start, _)) = edges.first_key_value() {
                    let mut path = Vec::new();
                    let mut dest = start;
                    while counts.get(dest) == Some(&1) {
                        let Some(src) = edges.remove(dest) else { break };
                        path.push((dest, src));
                        dest = src;
                        if dest == start {
                            cycles.push(path);
                            break;
                        }
                    }
                    edges.remove(start);
                }
                cycles
            },
            |group| cycles.extend(group),
        );
    }
    cycles
}

// The release reader rejects a shared title on a multi-episode file. A label
// for a different season or episode cannot establish which file this is.
fn episode_label(filename: &str, season: u32, episode: u32) -> Option<String> {
    let name = crate::Core::release_name::read_file(&filename.replace('_', " "));
    name.episode_title
        .filter(|_| episode != 0 && name.season == Some(season) && name.episode == Some(episode))
}

pub(super) fn episode_for_file(
    source: &AxonCatalogRecord,
    file: &AxonCatalogRecord,
) -> AxonCatalogRecord {
    let mut fresh = source.clone();
    fresh.set_file_path(file.file_path().into());
    fresh.set_raw_filename(file.raw_filename().into());
    fresh.set_fingerprint(*file.fingerprint());
    fresh.set_watched(file.is_watched());
    fresh.set_added_unix_secs(file.added_unix_secs());
    fresh.set_shelf_genre(file.shelf_genre().into());
    if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut fresh
        && let Some((_, number)) = file.episode_numbers()
    {
        *episode_number = number;
    }
    fresh
}

// The provider row in a partial refresh may now refer to a neighbouring
// episode. A number or a folder name alone never proves the intended title.
type Season = (u64, Option<u32>);

#[derive(Default)]
struct SeasonEvidence {
    parents: BTreeMap<Season, u64>,
    copies: BTreeMap<(u64, u64), usize>,
}

// Keep references to the original catalogue. A season can contain
// duplicate slots or a hidden witness, even with no native episode ID.
#[derive(Clone, Copy)]
struct SeasonFile<'a> {
    key: &'a String,
    row: &'a AxonCatalogRecord,
    number: u32,
    title: &'a str,
    native: Option<u64>,
}

// A direct series mapping and distinct, agreeing episode pairs in the same
// season are required. A conflicting or malformed link vetoes the mapping,
// including when it belongs to a hidden file. No transitive or local aliases.
fn season_evidence<'a>(
    catalog: &'a AxonDirectoryCatalog,
    hidden: &'a BTreeMap<String, AxonCatalogRecord>,
    wanted: &BTreeSet<Season>,
    eligible: impl Fn(&str) -> bool + Sync,
    mut collect: impl FnMut(Season, SeasonFile<'a>),
) -> SeasonEvidence {
    use crate::Core::models::{SeriesLinks, native_id};
    // Resolve the complete library before narrowing the local work. Even
    // an IMDb-only rival can dispute a position or a supporting ID.
    let links = SeriesLinks::build(
        catalog.entries.values().chain(hidden.values()),
        std::path::Path::new(&catalog.library_root),
    );
    let claims =
        imdb_data::EpisodeClaims::existing(catalog.entries.values().chain(hidden.values()));
    let shows: HashSet<_> = wanted.iter().map(|&(show, _)| show).collect();
    let mut evidence = SeasonEvidence::default();
    let mut blocked = BTreeSet::new();
    let mut anchors = BTreeMap::<_, Vec<_>>::new();

    enum Observation<'a> {
        Conflict(u64),
        File(Season, SeasonFile<'a>, Option<u64>),
    }
    parallel::select(
        catalog.entries.iter().chain(hidden),
        128,
        |(key, row)| {
            let AxonCatalogRecord::TvSeriesEpisode {
                series_tvdb_id,
                episode_tvdb_id,
                season_number,
                episode_number,
                episode_name,
                ..
            } = row
            else {
                return None;
            };
            let show = native_id(series_tvdb_id)?;
            if !shows.contains(&show) {
                return None;
            }
            let conflict = Some(Observation::Conflict(show));
            let Some(parent) = series_identity(row) else {
                return conflict;
            };
            if let Some(id) = parent
                && links.resolve(&format!("tvdb:{show}"))
                    != format!("id:{}", imdb_data::title_id(id))
            {
                return conflict;
            }
            let season = (show, *season_number);
            let file = SeasonFile {
                key,
                row,
                number: *episode_number,
                title: episode_name,
                native: native_id(episode_tvdb_id),
            };
            let mut anchor = None;
            if file.native.is_some() {
                let Some(episode) = episode_identity(row, parent) else {
                    return conflict;
                };
                if let (Some(parent), Some(id)) = (parent, episode) {
                    if !claims.consistent_match(id) {
                        return conflict;
                    }
                    if wanted.contains(&season)
                        && !hidden.contains_key(key)
                        && eligible(key)
                        && !row.is_manual_match()
                    {
                        anchor = Some(parent);
                    }
                }
            }
            Some(Observation::File(season, file, anchor))
        },
        |observation| match observation {
            Observation::Conflict(show) => {
                blocked.insert(show);
            }
            Observation::File(season, file, anchor) => {
                // A duplicate native page in another season still counts.
                if let Some(ep) = file.native {
                    *evidence.copies.entry((season.0, ep)).or_default() += 1;
                    if let Some(parent) = anchor {
                        anchors
                            .entry((season, parent))
                            .or_default()
                            .push((file.number, ep));
                    }
                }
                if wanted.contains(&season) {
                    collect(season, file);
                }
            }
        },
    );
    for ((season, parent), records) in anchors {
        if blocked.contains(&season.0) {
            continue;
        }
        let mut slots = records.into_iter().filter_map(|(number, ep)| {
            (evidence.copies.get(&(season.0, ep)) == Some(&1)).then_some(number)
        });
        if let Some(first) = slots.next()
            && slots.any(|number| number != first)
        {
            evidence.parents.insert(season, parent);
        }
    }
    evidence
}

fn unlinked_episode(row: &AxonCatalogRecord) -> Option<(Season, u64)> {
    use crate::Core::models::native_id;
    let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        season_number: season,
        ..
    } = row
    else {
        return None;
    };
    if !row.missing_episode_rating()
        || row.is_manual_match()
        || row.fingerprint().is_unknown()
        || episode_identity(row, series_identity(row)?) != Some(None)
    {
        return None;
    }
    Some((
        (native_id(series_tvdb_id)?, *season),
        native_id(episode_tvdb_id)?,
    ))
}

fn lost_link(row: &AxonCatalogRecord) -> Option<(Season, u64)> {
    let ids = unlinked_episode(row)?;
    (series_identity(row) == Some(None)).then_some(ids)
}

pub(super) fn restore_parent(row: &mut AxonCatalogRecord, id: u64) {
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = row
    {
        *series_imdb_id = imdb_data::title_id(id);
        *series_imdb_url = omdb::imdb_title_url(series_imdb_id);
        row.set_imdb_listed_unix_secs(0);
        row.set_imdb_rated_unix_secs(0);
    }
}

// The scan path only moves complete permutations. Partial chains require
// independent verification against the IMDb season listing during search.
pub(super) fn lost_cycle_parents(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    scan: &ScanResult,
    retained: &HashSet<&str>,
) -> BTreeMap<String, u64> {
    if scan.walk_incomplete || scan.cancelled {
        return BTreeMap::new();
    }
    let mut pending = Vec::new();
    let mut wanted = BTreeSet::new();
    parallel::select(
        catalog.entries.iter(),
        256,
        |(key, row)| {
            let (season, ep) = lost_link(row)?;
            season.1.map(|_| (key, season, ep))
        },
        |(key, season, ep)| {
            pending.push((key, season, ep));
            wanted.insert(season);
        },
    );
    if pending.is_empty() {
        return BTreeMap::new();
    }
    let evidence = season_evidence(
        catalog,
        hidden,
        &wanted,
        |key| {
            scan.seen_keys.contains(key)
                && !scan.is_protected(key)
                && !scan.deferred_replacements.contains_key(key)
                && !retained.contains(key)
        },
        |_, _| {},
    );
    pending
        .into_iter()
        .filter_map(|(key, season, ep)| {
            if evidence.copies.get(&(season.0, ep)) != Some(&1) {
                return None;
            }
            Some((key.clone(), *evidence.parents.get(&season)?))
        })
        .collect()
}

// A season listing can omit the episode entirely. No native episode
// means there is nothing to move between files. Keep the same requirements
// for the series, local position, filename and independent IMDb title.
fn series_only_gap(row: &AxonCatalogRecord) -> Option<Season> {
    let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        episode_tmdb_id,
        season_number,
        ..
    } = row
    else {
        return None;
    };
    if !row.missing_episode_rating()
        || row.is_manual_match()
        || row.fingerprint().is_unknown()
        || !scores::missing(episode_tvdb_id)
        || !scores::missing(episode_tmdb_id)
        || series_identity(row) != Some(None)
        || episode_identity(row, None) != Some(None)
    {
        return None;
    }
    Some((models::native_id(series_tvdb_id)?, *season_number))
}

// A filename difference is a reason to ask for more evidence. Keep it in
// the proposal until the IMDb listing and both surrounding episodes have
// been checked. The stored title is never replaced by a word substitution.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Neighbour {
    pub(super) key: String,
    pub(crate) number: u32,
    pub(crate) id: u64,
    pub(crate) title: String,
    native: u64,
    file: models::FileFingerprint,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TitleCheck {
    pub(crate) filename_title: String,
    pub(crate) neighbours: [Neighbour; 2],
}

pub(crate) struct EpisodeRecovery {
    pub(crate) row: AxonCatalogRecord,
    pub(crate) check: Option<Box<TitleCheck>>,
}

impl From<AxonCatalogRecord> for EpisodeRecovery {
    fn from(row: AxonCatalogRecord) -> Self {
        Self { row, check: None }
    }
}

pub(super) fn filename_show_agrees(row: &AxonCatalogRecord) -> bool {
    let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        year_display,
        ..
    } = row
    else {
        return false;
    };
    let name = crate::Core::release_name::read_file(&row.raw_filename().replace('_', " "));
    let show = omdb::comparable_title(show_name);
    !show.is_empty()
        && omdb::comparable_title(&name.title) == show
        && name
            .year
            .is_none_or(|y| omdb::first_year_in(year_display) == Some(y))
}

fn same_show_for_repair(row: &AxonCatalogRecord, sibling: &AxonCatalogRecord) -> bool {
    let describe = |r: &AxonCatalogRecord| match r {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            ..
        } => Some((
            omdb::comparable_title(show_name),
            omdb::first_year_in(year_display),
        )),
        _ => None,
    };
    matches!((describe(row), describe(sibling)), (Some(a), Some(b)) if a == b && !a.0.is_empty())
}

pub(super) fn interior_word_variant(stored: &str, label: &str) -> bool {
    // Keep articles, parts, years, numeric tokens and the first and last
    // words significant. Never infer a series or a score from this test.
    // Words compare as search compares them, whatever their letters' case.
    fn tokens(s: &str) -> Vec<String> {
        shelf::search_key(s)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    }
    let a = tokens(stored);
    let b = tokens(label);
    if a.len() < 5 || a.len() != b.len() || a.first() != b.first() || a.last() != b.last() {
        return false;
    }
    let mut changes = a.iter().zip(&b).filter(|(left, right)| left != right);
    let Some((left, right)) = changes.next() else {
        return false;
    };
    let ordinal = |word: &str| {
        matches!(
            word,
            "zero"
                | "one"
                | "eleven"
                | "twelve"
                | "thirteen"
                | "fourteen"
                | "fifteen"
                | "sixteen"
                | "seventeen"
                | "eighteen"
                | "nineteen"
                | "twenty"
                | "thirty"
                | "forty"
                | "fifty"
                | "sixty"
                | "seventy"
                | "eighty"
                | "ninety"
                | "hundred"
                | "thousand"
                | "twelfth"
                | "twentieth"
                | "thirtieth"
                | "fortieth"
                | "fiftieth"
                | "sixtieth"
                | "seventieth"
                | "eightieth"
                | "ninetieth"
                | "hundredth"
                | "thousandth"
                | "two"
                | "three"
                | "four"
                | "five"
                | "six"
                | "seven"
                | "eight"
                | "nine"
                | "ten"
                | "first"
                | "second"
                | "third"
                | "fourth"
                | "fifth"
                | "sixth"
                | "seventh"
                | "eighth"
                | "ninth"
                | "tenth"
        ) || word.ends_with("teenth")
            || word == "eleventh"
            || word.bytes().all(|ch| b"ivxlcdm".contains(&ch))
    };
    changes.next().is_none()
        && left.chars().chain(right.chars()).all(char::is_alphabetic)
        && !ordinal(left)
        && !ordinal(right)
        && !a
            .iter()
            .chain(b.iter())
            .any(|w| matches!(w.as_str(), "part" | "chapter" | "episode" | "volume"))
}

// A proposal is a private search input. Nothing is written until a unique
// season title, an unclaimed episode page and a usable score all agree.
// Rebuild this map when results arrive so a new hidden conflict wins.
pub(crate) fn rating_recoveries(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
) -> BTreeMap<String, EpisodeRecovery> {
    let mut wanted = BTreeSet::new();
    parallel::select(
        catalog.entries.values(),
        256,
        |row| {
            unlinked_episode(row)
                .map(|v| v.0)
                .or_else(|| series_only_gap(row))
        },
        |season| {
            wanted.insert(season);
        },
    );
    let mut found = BTreeMap::new();
    if wanted.is_empty() {
        return found;
    }
    // Save one excess row as a marker. A season that exceeds the limit
    // must be rejected as a whole, never analysed as a truncated list.
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let evidence = season_evidence(
        catalog,
        hidden,
        &wanted,
        |_| true,
        |season, file| {
            let rows = groups.entry(season).or_default();
            if rows.len() <= MAX_SEASON {
                rows.push(file);
            }
        },
    );
    // Every season sees the complete set of conflicts, including claims
    // from later windows. Only independent proposals leave the workers.
    // Bound the number of pending proposals by episode count. One
    // window of 4,096 seasons could contain several million files.
    let mut ready = groups
        .iter()
        .filter_map(|(&season, rows)| {
            if rows.len() > MAX_SEASON {
                return None;
            }
            Some((season, *evidence.parents.get(&season)?, rows.as_slice()))
        })
        .peekable();
    let mut batch = Vec::new();
    while let Some(first) = ready.next() {
        let mut count = first.2.len();
        batch.push(first);
        while let Some(group) = ready.next_if(|g| count + g.2.len() <= parallel::ROW_BATCH) {
            count += group.2.len();
            batch.push(group);
        }
        parallel::project(
            batch.drain(..),
            32,
            |(season, parent, rows)| recover_season(season, parent, rows, &evidence, hidden),
            |proposals| found.extend(proposals),
        );
    }
    found
}

fn recover_season(
    season: Season,
    parent: u64,
    rows: &[SeasonFile<'_>],
    evidence: &SeasonEvidence,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
) -> Vec<(String, EpisodeRecovery)> {
    use crate::Core::{lookup::same_season_title, models::native_id};

    // Retain ambiguity for duplicate slots, labels and predecessors.
    fn unique<K: Ord>(index: &mut BTreeMap<K, Option<usize>>, key: K, i: usize) {
        index
            .entry(key)
            .and_modify(|v| *v = None)
            .or_insert(Some(i));
    }

    struct Titles {
        stored: String,
        filename: Option<(String, String)>,
    }

    // Extract each filename label once. Hidden and manually matched
    // files can veto a label but cannot propose a repair.
    let stem = |title: &str| omdb::comparable_title(lookup::episode_stem(title));
    let titles = parallel::map(rows, |file| Titles {
        stored: stem(file.title),
        filename: lookup::filename_episode_label(file.row).map(|name| (stem(&name), name)),
    });
    let mut labels = BTreeMap::new();
    let mut slots = BTreeMap::new();
    let mut sources = BTreeMap::<_, Vec<_>>::new();
    for (i, file) in rows.iter().enumerate() {
        unique(&mut slots, file.number, i);
        sources
            .entry(titles[i].stored.as_str())
            .or_default()
            .push(i);
        if let Some((name, _)) = &titles[i].filename {
            unique(&mut labels, name.as_str(), i);
        }
    }
    let mut found = Vec::new();
    let mut confirmed = BTreeSet::new();
    let mut previous = BTreeMap::new();
    for (i, file) in rows.iter().enumerate() {
        let SeasonFile {
            key,
            row,
            number: n,
            title,
            native,
        } = *file;
        if hidden.contains_key(key) || row.is_manual_match() || slots[&n] != Some(i) {
            continue;
        }
        let Some((name, label)) = &titles[i].filename else {
            continue;
        };
        let label_key = name.as_str();
        let title_key = titles[i].stored.as_str();
        if !same_season_title(label, label)
            || !label.chars().any(char::is_alphabetic)
            || labels.get(label_key) != Some(&Some(i))
        {
            continue;
        }
        let Some(native) = native else {
            if series_only_gap(row) == Some(season)
                && (season.1.is_none() || filename_show_agrees(row))
                && (same_season_title(title, label)
                    || imdb_data::episode_placeholder(title, season.1, n))
                && sources
                    .get(label_key)
                    .is_none_or(|owners| owners.as_slice() == [i])
            {
                let mut candidate = row.clone();
                if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut candidate {
                    *episode_name = label.clone();
                }
                restore_parent(&mut candidate, parent);
                found.push((key.clone(), candidate.into()));
            }
            continue;
        };
        if !same_season_title(title, title) {
            // A valid native episode with a placeholder name still has
            // all the evidence required for a filename-based repair.
            if lost_link(row).is_some()
                && evidence.copies.get(&(season.0, native)) == Some(&1)
                && imdb_data::episode_placeholder(title, season.1, n)
                && !sources.contains_key(label_key)
                && (season.1.is_none() || filename_show_agrees(row))
            {
                let mut candidate = row.clone();
                if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut candidate {
                    *episode_name = label.clone();
                }
                restore_parent(&mut candidate, parent);
                found.push((key.clone(), candidate.into()));
            }
            continue;
        }
        // A variant can only propose the *existing* provider title for
        // the exact numbered slot. Neither version may occur elsewhere.
        if let Some(s) = season.1
            && s > 0
            && n > 1
            && n < u32::MAX
            && lost_link(row).is_some()
            && evidence.copies.get(&(season.0, native)) == Some(&1)
            && sources[title_key].len() == 1
            && !sources.contains_key(label_key)
            && !labels.contains_key(title_key)
            && interior_word_variant(title, label)
            && filename_show_agrees(row)
        {
            let neighbour = |position: u32| -> Option<Neighbour> {
                let at = slots.get(&position).copied().flatten()?;
                let SeasonFile {
                    key: source,
                    row: sibling,
                    title: sibling_title,
                    native,
                    ..
                } = rows[at];
                let ep = native?;
                let sibling_key = titles[at].stored.as_str();
                if hidden.contains_key(source)
                    || sibling.is_manual_match()
                    || sibling.fingerprint().is_unknown()
                    || series_identity(sibling) != Some(Some(parent))
                    || !filename_show_agrees(sibling)
                    || !same_show_for_repair(row, sibling)
                    || labels.get(sibling_key) != Some(&Some(at))
                    || evidence.copies.get(&(season.0, ep)) != Some(&1)
                    || sources[sibling_key].len() != 1
                    || !same_season_title(sibling_title, &titles[at].filename.as_ref()?.1)
                {
                    return None;
                }
                Some(Neighbour {
                    key: source.clone(),
                    number: position,
                    id: episode_identity(sibling, Some(parent))??,
                    title: sibling_title.to_owned(),
                    native: ep,
                    file: *sibling.fingerprint(),
                })
            };
            if let (Some(previous), Some(next)) = (neighbour(n - 1), neighbour(n + 1))
                && previous.id != next.id
                && previous.native != next.native
            {
                let mut candidate = row.clone();
                restore_parent(&mut candidate, parent);
                found.push((
                    key.clone(),
                    EpisodeRecovery {
                        row: candidate,
                        check: Some(Box::new(TitleCheck {
                            filename_title: label.clone(),
                            neighbours: [previous, next],
                        })),
                    },
                ));
            }
            continue;
        }
        if same_season_title(title, label)
            || (season.1.is_none()
                && imdb_data::tv::similar_spelling(title, label)
                && !sources.contains_key(label_key))
        {
            if series_identity(row) == Some(Some(parent))
                && episode_identity(row, Some(parent)).flatten().is_some()
            {
                confirmed.insert(i);
            } else if lost_link(row).is_some()
                && evidence.copies.get(&(season.0, native)) == Some(&1)
                && sources[title_key].len() == 1
            {
                let mut candidate = row.clone();
                restore_parent(&mut candidate, parent);
                found.push((key.clone(), candidate.into()));
            }
        } else if season.1.is_some()
            && unlinked_episode(row).is_some()
            && series_identity(row).is_some_and(|saved| saved.is_none_or(|id| id == parent))
            && let Some(&Some(next)) = labels.get(title_key)
            && let Some((_, next_label)) = &titles[next].filename
            && same_season_title(title, next_label)
            && let AxonCatalogRecord::TvSeriesEpisode {
                episode_tmdb_id, ..
            } = row
            && native_id(episode_tmdb_id).is_none()
        {
            unique(&mut previous, next, i);
        }
    }
    // Walk backwards from a verified duplicate. A lone renamed file,
    // two competing predecessors, or a chain without a verified end is
    // insufficient. Never reuse a native episode ID for a different title.
    for end in confirmed {
        let mut next = end;
        while let Some(Some(i)) = previous.remove(&next) {
            let SeasonFile {
                key,
                row,
                native: Some(native),
                ..
            } = rows[i]
            else {
                break;
            };
            let Some((own, label)) = &titles[i].filename else {
                break;
            };
            let title_key = titles[i].stored.as_str();
            let expected = if next == end { 2 } else { 1 };
            if sources[title_key].len() != expected
                || (next == end && Some(native) != rows[next].native)
                || evidence.copies.get(&(season.0, native)) != Some(&expected)
            {
                break;
            }
            let mut candidate = match sources.get(own.as_str()).map(Vec::as_slice) {
                Some([source])
                    if previous.get(&i) == Some(&Some(*source))
                        && same_season_title(rows[*source].title, label)
                        && rows[*source]
                            .native
                            .is_some_and(|ep| evidence.copies.get(&(season.0, ep)) == Some(&1)) =>
                {
                    episode_for_file(rows[*source].row, row)
                }
                None => {
                    let mut new = row.clone();
                    if let AxonCatalogRecord::TvSeriesEpisode {
                        episode_tvdb_id,
                        episode_name,
                        details,
                        ..
                    } = &mut new
                    {
                        episode_tvdb_id.clear();
                        *episode_name = label.clone();
                        // Episode-specific metadata belongs to the other file.
                        details.runtime.clear();
                        details.director.clear();
                        details.plot.clear();
                        details.rotten_tomatoes.clear();
                        details.metacritic.clear();
                    }
                    new
                }
                _ => break,
            };
            // Keep the destination's live series information, including
            // lookups completed while the episode search was open.
            candidate.set_series_plot(row.series_plot());
            candidate.set_series_imdb_rating(row.series_imdb_rating());
            candidate.set_poster_url(row.poster_url().to_owned());
            restore_parent(&mut candidate, parent);
            found.push((key.clone(), candidate.into()));
            next = i;
        }
    }
    found
}

pub(super) fn reconcile_episode_order(
    catalog: &mut AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    scan: &ScanResult,
    retained_sources: &HashSet<&str>,
    edits: &mut RecordEdits,
) {
    let recovered = lost_cycle_parents(catalog, hidden, scan, retained_sources);
    let moves = episode_cycles(
        catalog,
        &BTreeMap::new(),
        &recovered,
        scan,
        retained_sources,
    )
    .into_iter()
    .filter(|cycle| {
        // A partial recovery must not displace a working match.
        let missing = cycle
            .iter()
            .filter(|(to, _)| recovered.contains_key(*to))
            .count();
        missing == 0
            || missing == cycle.len()
            || cycle.iter().all(|(key, _)| {
                let row = &catalog.entries[*key];
                row.missing_episode_rating()
                    && episode_identity(row, series_identity(row).flatten()) == Some(None)
            })
    })
    .flatten();
    // Read all source records before replacing any destination in a cycle.
    let mut replacements = Vec::new();
    parallel::project(
        moves,
        128,
        |(to, from)| {
            let mut fresh = episode_for_file(&catalog.entries[from], &catalog.entries[to]);
            if let Some(&id) = recovered.get(from) {
                restore_parent(&mut fresh, id);
            }
            (to.clone(), fresh)
        },
        |row| replacements.push(row),
    );
    for (key, fresh) in replacements {
        let old = catalog.entries.get_mut(&key).unwrap();
        edits.note(&key, old, &fresh);
        *old = fresh;
    }
}

// An unchanged file can already have the correct episode while a fresh
// search returns the provider's episode at the same *number*. Do not merge
// that other episode over the saved ID and score, even for a partial batch.
pub(super) fn contradicts_saved_order(
    saved: &AxonCatalogRecord,
    fresh: &AxonCatalogRecord,
) -> bool {
    let (
        AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id: show,
            series_tmdb_id: tmdb,
            episode_tvdb_id: id,
            episode_name: title,
            season_number: Some(season),
            episode_number: number,
            ..
        },
        AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id: new_show,
            series_tmdb_id: new_tmdb,
            episode_tvdb_id: new_id,
            episode_name: new_title,
            ..
        },
    ) = (saved, fresh)
    else {
        return false;
    };
    let (Some(Some(parent)), Some(returned)) = (series_identity(saved), series_identity(fresh))
    else {
        return false;
    };
    let native = models::native_id;
    // A title-based repair can disprove the old TVDb episode without
    // telling us its replacement. A later number-only response is still
    // displaced if the saved IMDb episode is valid and the file agrees.
    let displaced = match (native(id), native(new_id)) {
        (Some(a), Some(b)) => a != b,
        (None, Some(_)) if scores::missing(id) => {
            episode_identity(saved, Some(parent)).flatten().is_some()
        }
        _ => false,
    };
    !saved.is_manual_match()
        && !fresh.is_manual_match()
        && displaced
        && native(show).is_some_and(|n| Some(n) == native(new_show))
        && native(tmdb)
            .zip(native(new_tmdb))
            .is_none_or(|(a, b)| a == b)
        && returned.is_none_or(|id| id == parent)
        && saved.episode_numbers() == fresh.episode_numbers()
        && saved.raw_filename() == fresh.raw_filename()
        && !saved.fingerprint().is_unknown()
        && scanner::cached_file(*saved.fingerprint(), *fresh.fingerprint())
        && episode_label(saved.raw_filename(), *season, *number).is_some_and(|label| {
            lookup::same_season_title(title, &label)
                && !lookup::same_season_title(new_title, &label)
        })
}
