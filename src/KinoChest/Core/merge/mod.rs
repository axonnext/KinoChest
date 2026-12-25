mod episodes;
mod keep;
#[cfg(test)]
mod tests;

use crate::Core::{
    imdb_data, lookup,
    models::{self, AxonCatalogRecord, AxonDirectoryCatalog, PosterKind},
    omdb, parallel,
    scanner::{self, ScanResult, episode_identity, episode_to_rate, series_identity},
    scores, shelf,
};
#[cfg(test)]
use episodes::{MAX_SEASON, lost_cycle_parents, restore_parent};
pub(crate) use episodes::{TitleCheck, rating_recoveries};
use episodes::{
    contradicts_saved_order, episode_cycles, episode_for_file, filename_show_agrees,
    interior_word_variant, reconcile_episode_order,
};
use keep::{
    keep_choices, keep_episode_on_series_reply, same_native_episode, set_title_lookup_time,
};
#[cfg(test)]
use keep::{keep_known_year, same_identity};
pub(crate) use keep::{keep_live_choices, keep_show_choices};
use std::collections::{BTreeMap, BTreeSet, HashSet};

// Resolve returning provider-order cycles before merging live choices.
// Only a complete, unambiguous cycle can route fresh details to another
// file. Otherwise use the saved match and update only the file facts.
fn ordered_refreshes(
    catalog: &AxonDirectoryCatalog,
    scan: &ScanResult,
    retained_sources: &HashSet<&str>,
) -> BTreeMap<String, AxonCatalogRecord> {
    let mut displaced = BTreeMap::new();
    parallel::select(
        scan.resolved.iter(),
        128,
        |(key, fresh)| {
            (fresh.episode_numbers().is_some()
                && !scan.renamed_from.contains_key(key)
                && !scan.exchanged.contains_key(key)
                && catalog
                    .entries
                    .get(key)
                    .is_some_and(|old| contradicts_saved_order(old, fresh)))
            .then_some((key, fresh))
        },
        |(key, row)| {
            displaced.insert(key, row);
        },
    );
    if displaced.is_empty() {
        return BTreeMap::new();
    }
    let mut transfers = BTreeMap::new();
    // Include cached siblings in the uniqueness checks. Never transfer
    // from a cached, deferred or otherwise unverified member of a cycle.
    for cycle in episode_cycles(
        catalog,
        &displaced,
        &BTreeMap::new(),
        scan,
        retained_sources,
    ) {
        if cycle.iter().all(|&(to, from)| {
            let Some(source) = displaced.get(from) else {
                return false;
            };
            let saved = &catalog.entries[to];
            let parent = series_identity(saved).flatten();
            displaced.contains_key(to)
                && same_native_episode(source, saved)
                && matches!(
                    (episode_identity(source, parent), episode_identity(saved, parent)),
                    (Some(a), Some(b)) if a.zip(b).is_none_or(|(a, b)| a == b)
                )
        }) {
            for (to, from) in cycle {
                transfers.insert(to, displaced[from]);
            }
        }
    }
    // Choose the source before cloning. A complete transfer otherwise
    // copies the saved record only to discard it immediately afterwards.
    let mut corrected = BTreeMap::new();
    parallel::project(
        displaced.iter(),
        128,
        |(&key, &incoming)| {
            let row = if let Some(source) = transfers.get(key) {
                episode_for_file(source, incoming)
            } else {
                let mut kept = catalog.entries[key].clone();
                kept.set_file_path(incoming.file_path().into());
                kept.set_fingerprint(*incoming.fingerprint());
                kept
            };
            (key.clone(), row)
        },
        |(key, row)| {
            corrected.insert(key, row);
        },
    );
    corrected
}

/// Takes out again the videos deleted (Delete, in a context menu) while a scan ran: a file the
/// scan looked up before it was deleted is in the scan's results, and merging them puts it back.
/// Returns how many were taken out.
pub fn forget_deleted(catalog: &mut AxonDirectoryCatalog, deleted: &HashSet<String>) -> usize {
    deleted
        .iter()
        .filter(|key| catalog.entries.remove(key.as_str()).is_some())
        .count()
}

/// The videos a metadata update touched, so that its save carries only them rather than a
/// copy of every other video in the library. A change to a file's identity must still go
/// through reconciliation of the entire library.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecordEdits {
    pub keys: BTreeSet<String>,
    pub identity_changed: bool,
    pub old_posters: BTreeSet<(PosterKind, String)>,
}

impl RecordEdits {
    pub fn note(&mut self, key: &str, before: &AxonCatalogRecord, after: &AxonCatalogRecord) {
        self.keys.insert(key.to_owned());
        self.identity_changed |= crate::Core::catalogue::check_edit(Some(before), after).is_err();
        self.note_poster(before, after.poster_kind(), after.poster_url());
    }

    fn note_poster(&mut self, before: &AxonCatalogRecord, kind: PosterKind, url: &str) {
        if let Some(old) = Self::replaced_poster(before, kind, url) {
            self.old_posters.insert(old);
        }
    }

    fn replaced_poster(
        before: &AxonCatalogRecord,
        kind: PosterKind,
        url: &str,
    ) -> Option<(PosterKind, String)> {
        let old = before.poster_url().trim();
        (!old.is_empty() && (before.poster_kind() != kind || old != url.trim()))
            .then(|| (before.poster_kind(), old.to_owned()))
    }
}

/// One accepted move. A different volume can assign a new file number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relocation {
    pub key: String,
    pub before: models::FileFingerprint,
    pub after: models::FileFingerprint,
}

/// What a merge changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MergeSummary {
    pub added: usize,
    pub updated: usize,
    pub moved: usize,
    /// Original keys mapped to their committed destinations, including swaps.
    pub relocated: BTreeMap<String, Relocation>,
    pub refreshed: usize,
    pub pruned: usize,
    /// The posters of the videos pruned, each one's kind and URL (empty for a video without
    /// one), whose files may now be unwanted.
    pub pruned_posters: Vec<(PosterKind, String)>,
    pub edits: RecordEdits,
}

impl MergeSummary {
    pub fn needs_full_save(&self) -> bool {
        self.added != 0
            || self.moved != 0
            || self.pruned != 0
            || self.refreshed != 0
            || self.edits.identity_changed
    }

    pub fn changed(&self) -> bool {
        self.added + self.updated + self.moved + self.refreshed + self.pruned > 0
    }
}

/// Capture series overrides before a scan or manual correction changes group membership.
pub fn series_shelves(catalog: &AxonDirectoryCatalog) -> BTreeMap<String, String> {
    shelves_for(catalog, catalog.entries.iter())
}

fn shelves_for<'a>(
    catalog: &AxonDirectoryCatalog,
    records: impl Iterator<Item = (&'a String, &'a AxonCatalogRecord)>,
) -> BTreeMap<String, String> {
    let mut shelves = BTreeMap::new();
    parallel::select(
        records,
        256,
        |(key, record)| {
            let shelf = record.shelf_genre().trim();
            if shelf.is_empty() {
                return None;
            }
            let (season, episode) = record.episode_numbers()?;
            if shelf::series_extra(key) {
                return None;
            }
            let group = catalog.series_links.identity_key(record)?;
            Some((group, shelf::episode_order(season, episode), shelf))
        },
        |(group, order, shelf)| {
            // Match the series panel. Catalogue iteration breaks ties by file key
            // even when the candidates land in different worker windows.
            let chosen = shelves.entry(group).or_insert((order, shelf));
            if order < chosen.0 {
                *chosen = (order, shelf);
            }
        },
    );
    shelves
        .into_iter()
        .map(|(key, (_, shelf))| (key, shelf.to_owned()))
        .collect()
}

pub fn apply_series_shelves(
    catalog: &mut AxonDirectoryCatalog,
    shelves: &BTreeMap<String, String>,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
) -> Vec<String> {
    let mut updated = Vec::new();
    update_series(catalog, shelves, hidden, None, |key, _| {
        updated.push(key.to_owned())
    });
    updated
}

#[derive(Default)]
struct SeriesChange {
    changed: bool,
    regroup: bool,
    old_poster: Option<(PosterKind, String)>,
}

// Resolve each episode's identity only once for its manual shelf and any
// series reply. All workers see the same links after pruning. Wait until
// all rows have been updated before rebuilding links for renamed shows.
fn update_series(
    catalog: &mut AxonDirectoryCatalog,
    shelves: &BTreeMap<String, String>,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    scan: Option<&ScanResult>,
    mut note: impl FnMut(&str, SeriesChange),
) {
    // An episode may have gained an IMDb ID, changing the key for a
    // previously local TVDb or TMDB shelf. An existing destination wins.
    catalog.reindex_series_with_hidden(hidden);
    let carried = series_shelves(catalog);
    // A filtered extra may be the last episode left with the user's choice.
    // Use it only when neither the old nor the new visible series has a shelf.
    let filtered = shelves_for(catalog, hidden.iter());
    let links = &catalog.series_links;
    let mut linked = BTreeMap::new();
    if let Some(scan) = scan {
        for (id, info) in &scan.series_info {
            // A canonical group's own reply takes precedence over its aliases.
            let group = links.resolve(id);
            if id.as_str() == group {
                linked.insert(group, info);
            } else {
                linked.entry(group).or_insert(info);
            }
        }
    }
    if shelves.is_empty() && carried.is_empty() && filtered.is_empty() && linked.is_empty() {
        return;
    }
    let chosen = |group: &str| {
        shelves
            .get(group)
            .or_else(|| carried.get(group))
            .or_else(|| filtered.get(group))
    };
    // If only some filenames include the show's year, the two local
    // identities still share one genre chooser. Fill only missing choices
    // so either season can remain on its shelf when the other is removed.
    let mut shared = BTreeMap::new();
    for (undated, dated) in catalog.series_links.local_year_pairs() {
        match (chosen(undated), chosen(dated)) {
            (Some(genre), None) => {
                shared.insert(dated, genre);
            }
            (None, Some(genre)) => {
                shared.insert(undated, genre);
            }
            _ => {}
        }
    }
    let started = scan.map_or(0, |scan| scan.started_unix_secs);
    let update = |record: &mut AxonCatalogRecord| {
        let mut change = SeriesChange::default();
        let Some(group) = links.identity_key(record) else {
            return change;
        };
        if let Some(shelf) = chosen(&group).or_else(|| shared.get(group.as_str()).copied())
            && record.shelf_genre() != shelf.as_str()
        {
            record.set_shelf_genre(shelf.clone());
            change.changed = true;
        }
        let Some(info) = linked.get(group.as_str()) else {
            return change;
        };
        // A Fix Match made after the lookup still takes precedence over the
        // provider's reply, even when the user also moved the series to a shelf.
        if record.is_manual_match() && started != 0 && record.last_lookup_unix_secs() >= started {
            return change;
        }
        let rating = if record.imdb_rated_unix_secs() > 0
            && !scores::imdb_label(record.series_imdb_rating()).is_empty()
        {
            ""
        } else {
            &info.imdb_rating
        };
        if !info.poster_url.is_empty() {
            change.old_poster =
                RecordEdits::replaced_poster(record, record.poster_kind(), &info.poster_url);
        }
        // Only title and date changes can alter local series membership.
        if let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            ..
        } = &*record
        {
            change.regroup = (!scores::missing(&info.show_name) && show_name != &info.show_name)
                || (models::known_year_display(&info.year_display)
                    && year_display != info.year_display.trim());
        }
        change.changed |= record.apply_series_info(
            &info.show_name,
            &info.year_display,
            &info.poster_url,
            &info.plot,
            rating,
        );
        change
    };
    let mut regroup = false;
    let mut accept = |key: &str, change: SeriesChange| {
        regroup |= change.regroup;
        if change.changed || change.old_poster.is_some() {
            note(key, change);
        }
    };

    // The map owns each record throughout. Hand out disjoint mutable borrows
    // for one window and combine the results in catalogue order on the caller.
    const GRAIN: usize = 128;
    let mut rows = catalog.entries.iter_mut();
    let mut batch = Vec::new();
    while rows.len() > 0 {
        let count = rows.len().min(parallel::ROW_BATCH);
        let window = rows.by_ref().take(count);
        if count < 2 * GRAIN || crate::Core::resources::local_limit() == 1 {
            for (key, row) in window {
                accept(key, update(row));
            }
            continue;
        }
        batch.extend(window.map(|(key, row)| (key, row, SeriesChange::default())));
        parallel::for_each_mut(&mut batch, GRAIN, |(_, row, change)| *change = update(row));
        for (key, _, change) in batch.drain(..) {
            accept(key, change);
        }
    }
    if regroup {
        catalog.reindex_series_with_hidden(hidden);
    }
}

#[cfg(test)]
pub fn apply_scan_result(catalog: &mut AxonDirectoryCatalog, result: &ScanResult) -> MergeSummary {
    apply_scan_result_with_hidden(catalog, result, &BTreeMap::new())
}

/// A path can be both a source and a destination. Check the complete
/// mapping against the live catalogue before lifting even one record.
/// Late watched, shelf and manual match edits travel with the source.
fn stage_exchanges(
    catalog: &mut AxonDirectoryCatalog,
    result: &ScanResult,
) -> BTreeMap<String, AxonCatalogRecord> {
    let mut staged = BTreeMap::new();
    if result.exchanged.is_empty()
        || result.cancelled
        || result.walk_incomplete
        || result.folder_missing
    {
        return staged;
    }
    let moves = result
        .moved
        .iter()
        .map(|item| (&item.from, &item.to, item.fingerprint));
    let renames = result.resolved.iter().filter_map(|(to, record)| {
        result
            .renamed_from
            .get(to)
            .map(|from| (from, to, *record.fingerprint()))
    });
    let sources: HashSet<_> = result.exchanged.values().collect();
    if sources.len() != result.exchanged.len() {
        return staged;
    }
    let mut destinations = HashSet::new();
    for (from, to, fp) in moves.chain(renames) {
        if !sources.contains(from) && !result.exchanged.contains_key(to) {
            continue;
        }
        if result.exchanged.get(to) != Some(from)
            || !destinations.insert(to)
            || (!result.exchanged.contains_key(from) && !result.can_remove(from))
            || (!sources.contains(to) && catalog.entries.contains_key(to))
            || !result.seen_keys.contains(to)
            || result.is_protected(to)
            || result.filtered_keys.contains(to)
            || fp.object.is_none()
            || catalog.entries.get(from).map(|r| *r.fingerprint()) != Some(fp)
        {
            return staged;
        }
    }
    if destinations.len() == result.exchanged.len() {
        for key in sources {
            // All keys were checked above while we held exclusive access.
            if let Some((name, record)) = catalog.entries.remove_entry(key) {
                staged.insert(name, record);
            }
        }
    }
    staged
}

/// Only a confirmed move can take a record into or out of the hidden collection.
/// Recheck all live sources together before staging any of them.
pub(crate) fn apply_reviewed_scan(
    catalog: &mut AxonDirectoryCatalog,
    result: &ScanResult,
    hidden: &mut BTreeMap<String, AxonCatalogRecord>,
    confirmed: bool,
) -> MergeSummary {
    let into_hidden: Vec<_> = result
        .moved
        .iter()
        .filter(|m| result.filtered_keys.contains(&m.to))
        .collect();
    if (!into_hidden.is_empty() || !result.hidden_sources.is_empty())
        && (!confirmed || result.cancelled || result.walk_incomplete || result.folder_missing)
    {
        return MergeSummary::default();
    }
    let mut sources = HashSet::new();
    let mut destinations = HashSet::new();
    for moved in &into_hidden {
        if !sources.insert(&moved.from)
            || !destinations.insert(&moved.to)
            || !result.can_remove(&moved.from)
            || catalog.entries.contains_key(&moved.to)
            || hidden.contains_key(&moved.to)
            || !result.seen_keys.contains(&moved.to)
            || result.is_protected(&moved.to)
            || moved.fingerprint.object.is_none()
            || result.move_link_counts.get(&moved.to) != Some(&1)
            || catalog
                .entries
                .get(&moved.from)
                .map(|old| old.fingerprint())
                != Some(&moved.fingerprint)
        {
            return MergeSummary::default();
        }
    }
    if !result.hidden_sources.is_empty() {
        let mut checked = HashSet::new();
        for (to, row) in &result.resolved {
            let Some(from) = result
                .renamed_from
                .get(to)
                .filter(|key| result.hidden_sources.contains(*key))
            else {
                continue;
            };
            if !checked.insert(from)
                || !result.can_remove(from)
                || catalog.entries.contains_key(from)
                || catalog.entries.contains_key(to)
                || hidden.contains_key(to)
                || !result.seen_keys.contains(to)
                || result.is_protected(to)
                || row.fingerprint().object.is_none()
                || result.move_link_counts.get(to) != Some(&1)
                || hidden.get(from).map(|old| old.fingerprint()) != Some(row.fingerprint())
            {
                return MergeSummary::default();
            }
        }
        if checked.len() != result.hidden_sources.len() {
            return MergeSummary::default();
        }
        for from in checked {
            if let Some((key, row)) = hidden.remove_entry(from) {
                catalog.entries.insert(key, row);
            }
        }
    }
    // Move the live record directly so no hidden destination is included in
    // visible series actions, enrichment or pruning during the ordinary merge.
    for moved in &into_hidden {
        if let Some(mut record) = catalog.entries.remove(&moved.from) {
            record.set_file_path(moved.file_path.clone());
            record.set_raw_filename(moved.raw_filename.clone());
            hidden.insert(moved.to.clone(), record);
        }
    }
    let mut summary = apply_scan_result_with_hidden(catalog, result, hidden);
    for moved in into_hidden {
        summary.moved += 1;
        summary.relocated.insert(
            moved.from.clone(),
            Relocation {
                key: moved.to.clone(),
                before: moved.fingerprint,
                after: moved.fingerprint,
            },
        );
    }
    summary
}

/// Applies a finished scan to the live catalog. Runs on the UI thread, which owns the catalog.
///
/// The catalog may have changed while the scan ran (watched toggles, Fix Match, shelf choices);
/// those edits are newer than the scan and win: a re-resolved record keeps the current watched
/// flag, shelf choice, and date added, a manual match is never replaced, and an episode's own
/// rating is applied only while the record is still the episode it was asked for. Entries are
/// pruned only after a complete walk, and never beneath a folder that could not be read.
pub fn apply_scan_result_with_hidden(
    catalog: &mut AxonDirectoryCatalog,
    result: &ScanResult,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
) -> MergeSummary {
    let mut summary = MergeSummary::default();
    if result.folder_missing {
        return summary;
    }
    let mut shelves = series_shelves(catalog);
    // Local series keys include the folder. Track the original group of
    // each moved episode so a vacated folder cannot give its old shelf
    // to a different series that arrives during this same scan.
    let mut local_origins = BTreeMap::new();
    let mut note_origin = |to: &str, row: &AxonCatalogRecord| {
        if !shelves.is_empty()
            && !row.has_match()
            && let Some(group) = row.series_group_key()
            && shelves.contains_key(&group)
        {
            local_origins.insert(to.to_owned(), group);
        }
    };
    let mut staged = stage_exchanges(catalog, result);
    let mut retained_sources = HashSet::new();
    if staged.is_empty() {
        // An unavailable member invalidates the entire exchange. Its
        // missing starting path still owns the original viewing history.
        retained_sources.extend(result.exchanged.values().map(String::as_str));
    }
    // A partial scan keeps missing rows. A second name for one of them
    // must not become a fresh record and obscure its move on the next scan.
    // Index potential sources once. With one known volume a distinct file
    // number rules out a match, even if the file sizes and timestamps agree.
    let mut pending_volumes = std::collections::HashMap::new();
    let mut pending_files = HashSet::new();
    if (result.cancelled || result.walk_incomplete) && !result.resolved.is_empty() {
        parallel::select(
            catalog.entries.iter(),
            256,
            |(key, row)| {
                let fp = *row.fingerprint();
                (fp.modified_unix_secs != 0 && !result.seen_keys.contains(key)).then_some(fp)
            },
            |fp| {
                let volume = fp.object.map(|id| id[0]);
                let common = pending_volumes.entry(fp.content_stamp()).or_insert(volume);
                if *common != volume {
                    *common = None;
                }
                pending_files.insert(fp);
            },
        );
    }
    let mut inserted = HashSet::new();

    // 1. Moves first, so re-keyed records are in place before anything else looks them up.
    for moved in &result.moved {
        if !staged.contains_key(&moved.from)
            && (result.exchanged.contains_key(&moved.to) || !result.can_remove(&moved.from))
        {
            continue;
        }
        if catalog.entries.contains_key(&moved.to)
            || result.is_protected(&moved.to)
            || !result.seen_keys.contains(&moved.to)
            || (!result.exchanged.contains_key(&moved.to)
                && catalog
                    .entries
                    .get(&moved.from)
                    .is_some_and(|old| !old.fingerprint().can_move_to(moved.fingerprint)))
        {
            retained_sources.insert(moved.from.as_str());
            continue;
        }
        if let Some(mut record) = staged
            .remove(&moved.from)
            .or_else(|| catalog.entries.remove(&moved.from))
        {
            let before = *record.fingerprint();
            note_origin(&moved.to, &record);
            record.set_file_path(moved.file_path.clone());
            record.set_raw_filename(moved.raw_filename.clone());
            record.set_fingerprint(moved.fingerprint);
            inserted.insert(moved.to.as_str());
            catalog.entries.insert(moved.to.clone(), record);
            summary.moved += 1;
            summary.relocated.insert(
                moved.from.clone(),
                Relocation {
                    key: moved.to.clone(),
                    before,
                    after: moved.fingerprint,
                },
            );
        }
    }

    // 2. New and re-resolved records.
    let corrected = ordered_refreshes(catalog, result, &retained_sources);
    for (key, record) in &result.resolved {
        let record = corrected.get(key).unwrap_or(record);
        if let Some(source) = result.renamed_from.get(key) {
            if !staged.contains_key(source)
                && (result.exchanged.contains_key(key) || !result.can_remove(source))
            {
                continue;
            }
            if catalog.entries.contains_key(key)
                || result.is_protected(key)
                || !result.seen_keys.contains(key)
                || (!result.exchanged.contains_key(key)
                    && catalog
                        .entries
                        .get(source)
                        .is_some_and(|old| !old.fingerprint().can_move_to(*record.fingerprint())))
            {
                retained_sources.insert(source.as_str());
                continue;
            }
            let Some(mut current) = staged
                .remove(source)
                .or_else(|| catalog.entries.remove(source))
            else {
                continue;
            };
            // Unmatched shows group by name, year and directory. Compare
            // both records at the verified destination so a folder change
            // alone cannot erase a shelf selected during the scan.
            let before = *current.fingerprint();
            note_origin(key, &current);
            current.set_file_path(record.file_path().to_owned());
            // The verified file is still the same video. A lookup under its
            // new name can correct a match, but a miss cannot disprove one.
            let keep_match = current.has_match() && !record.has_match();
            let fresh = if current.is_manual_match() || keep_match {
                let mut pinned = current;
                pinned.set_raw_filename(record.raw_filename().to_owned());
                pinned.set_fingerprint(*record.fingerprint());
                if !pinned.is_manual_match() {
                    set_title_lookup_time(&mut pinned, record.last_lookup_unix_secs());
                }
                pinned
            } else {
                let mut fresh = record.clone();
                keep_choices(&mut fresh, &current, true, result.started_unix_secs);
                summary
                    .edits
                    .note_poster(&current, fresh.poster_kind(), fresh.poster_url());
                fresh
            };
            inserted.insert(key.as_str());
            catalog.entries.insert(key.clone(), fresh);
            summary.moved += 1;
            summary.relocated.insert(
                source.clone(),
                Relocation {
                    key: key.clone(),
                    before,
                    after: *record.fingerprint(),
                },
            );
            continue;
        }
        match catalog.entries.get_mut(key) {
            Some(current)
                if current.is_manual_match()
                    || (current.has_match()
                        && !record.has_match()
                        && !current.fingerprint().is_unknown()
                        && scanner::cached_file(*current.fingerprint(), *record.fingerprint())) =>
            {
                // An offline rename, or a folder that names another year,
                // schedules a later online lookup. A definitive miss
                // completes that attempt without losing the match or
                // asking again on every rescan.
                if !current.is_manual_match()
                    && record.last_lookup_unix_secs() != 0
                    && record.last_lookup_unix_secs() != current.last_lookup_unix_secs()
                {
                    set_title_lookup_time(current, record.last_lookup_unix_secs());
                    summary.edits.keys.insert(key.clone());
                }
                if current.fingerprint() != record.fingerprint()
                    || current.file_path() != record.file_path()
                {
                    current.set_fingerprint(*record.fingerprint());
                    current.set_file_path(record.file_path().to_string());
                    summary.refreshed += 1;
                }
            }
            Some(current) => {
                let mut fresh = record.clone();
                // A remounted library can have a different absolute root and
                // identical relative keys. Compare local groups at the new
                // path, just as for a verified move between relative keys.
                let relocated = current.file_path() != fresh.file_path();
                if relocated {
                    current.set_file_path(fresh.file_path().to_owned());
                }
                keep_episode_on_series_reply(&mut fresh, current);
                keep_choices(&mut fresh, current, false, result.started_unix_secs);
                if relocated || *current != fresh {
                    summary.edits.identity_changed |= relocated;
                    summary.edits.note(key, current, &fresh);
                    *current = fresh;
                }
            }
            None => {
                let fp = record.fingerprint();
                if !pending_files.is_empty()
                    && (pending_files.contains(fp)
                        || pending_volumes
                            .get(&fp.content_stamp())
                            .is_some_and(|volume| {
                                volume.is_none() || *volume != fp.object.map(|id| id[0])
                            }))
                {
                    continue;
                }
                inserted.insert(key.as_str());
                catalog.entries.insert(key.clone(), record.clone());
                summary.added += 1;
            }
        }
    }

    // 3. Prune confirmed removals before checking episode claims. A
    // vanished copy cannot reserve its old position or page. Protected
    // rows and sources of failed moves still participate in the checks.
    if !result.cancelled && !result.walk_incomplete {
        let before = catalog.entries.len();
        let pruned_posters = &mut summary.pruned_posters;
        catalog.entries.retain(|key, record| {
            let kept = retained_sources.contains(key.as_str()) || !result.can_remove(key);
            if !kept {
                pruned_posters.push((record.poster_kind(), record.poster_url().to_string()));
            }
            kept
        });
        summary.pruned = before - catalog.entries.len();
    }

    // 4. Check the live episode before applying this scan's own ID change.
    // Installing an ID can reset an old rating and its dataset timestamp.
    // A remount may teach us a file number. It must not replace evidence
    // that the file changed since a lookup, even on a second merge. Check
    // the fingerprint and request together, before any refresh is applied.
    let mut stale_episodes = HashSet::new();
    parallel::select(
        result.episode_ids.iter(),
        256,
        |checked| {
            let current = catalog.entries.get(&checked.key)?;
            (!scanner::cached_file(*current.fingerprint(), checked.fingerprint))
                .then_some(checked.key.as_str())
        },
        |key| {
            stale_episodes.insert(key);
        },
    );
    let mut ratings = Vec::new();
    parallel::select(
        result.ratings.iter(),
        128,
        |found| {
            let current = catalog.entries.get(&found.key)?;
            let same = scanner::cached_file(*current.fingerprint(), found.fingerprint);
            (!same || episode_to_rate(current).as_ref() == Some(&found.asked))
                .then_some((found, same))
        },
        |(found, same)| {
            if same {
                ratings.push(found);
            } else {
                stale_episodes.insert(found.key.as_str());
            }
        },
    );

    // 5. Refresh stale paths and fingerprints after a move or remount.
    for (key, file_path, fingerprint) in &result.refreshed {
        if !stale_episodes.contains(key.as_str())
            && let Some(current) = catalog.entries.get_mut(key)
            && (current.file_path() != file_path || current.fingerprint() != fingerprint)
        {
            current.set_file_path(file_path.clone());
            current.set_fingerprint(*fingerprint);
            summary.refreshed += 1;
        }
    }

    // Validate positive native and title replies against the same snapshot.
    // A negative lookup updates the check date without claiming a page.
    let mut proposed = Vec::new();
    for checked in &result.episode_ids {
        let Some(record) = catalog.entries.get_mut(&checked.key) else {
            continue;
        };
        if checked.imdb_id.is_some() {
            let mut updated = record.clone();
            if checked.apply_to(&mut updated) {
                proposed.push((checked, updated));
            }
        } else if checked.apply_to(record) {
            summary.edits.keys.insert(checked.key.clone());
        }
    }
    if !proposed.is_empty() || ratings.iter().any(|found| found.numbered_id.is_some()) {
        let mut claims =
            imdb_data::EpisodeClaims::existing(catalog.entries.values().chain(hidden.values()));
        for (_, row) in &proposed {
            claims.observe_record(row);
        }
        for (checked, row) in proposed {
            if claims.permits_scan_link(&row, checked.by_title(), &result.numbering) {
                catalog.entries.insert(checked.key.clone(), row);
                summary.edits.keys.insert(checked.key.clone());
            }
        }

        // A numbered lookup can verify a score without authorising a page
        // change. Check every such answer together, only after stronger
        // native and title links have been decided. Never save these IDs.
        let mut numbered = Vec::new();
        ratings.retain(|&found| {
            let Some(id) = found.numbered_id.as_deref() else {
                return true;
            };
            if found.queried_id.is_none()
                && found.asked.expected_id.is_none()
                && found.asked.expected_title.is_none()
                && let Some(mut candidate) = catalog.entries.get(&found.key).cloned()
                && candidate.set_episode_imdb_id(id)
                && let Some(Some(number)) =
                    episode_identity(&candidate, series_identity(&candidate).flatten())
            {
                claims.observe_record(&candidate);
                numbered.push((found, number));
            }
            false
        });
        ratings.extend(numbered.into_iter().filter_map(|(found, id)| {
            claims
                .permits_number(id, &result.numbering)
                .then_some(found)
        }));
    }

    // An answer obtained by ID belongs only to the episode that accepted
    // that ID. An overlapping edit or a rejected cross-reference wins.
    for found in ratings {
        if let Some(current) = catalog.entries.get_mut(&found.key)
            && found.matches_episode(current)
        {
            current.set_imdb_rating(found.rating.clone(), found.looked_up_at);
            summary.edits.keys.insert(found.key.clone());
        }
    }

    if !local_origins.is_empty() {
        // A sibling still belonging to this group (even under a new
        // filename) keeps the destination shelf ahead of incoming choices.
        let mut vacated: HashSet<_> = local_origins.values().collect();
        for (key, row) in &catalog.entries {
            if let Some(group) = row.series_group_key()
                && (!inserted.contains(key.as_str()) || local_origins.get(key) == Some(&group))
            {
                vacated.remove(&group);
            }
        }
        shelves.retain(|group, _| !vacated.contains(group));
    }
    reconcile_episode_order(
        catalog,
        hidden,
        result,
        &retained_sources,
        &mut summary.edits,
    );
    // 6. Apply the shelf and shared series reply to each surviving episode.
    update_series(catalog, &shelves, hidden, Some(result), |key, change| {
        if change.changed {
            summary.edits.keys.insert(key.to_owned());
        }
        if let Some(poster) = change.old_poster {
            summary.edits.old_posters.insert(poster);
        }
    });

    // A new or moved video that also received a series update is still
    // one new or moved video. Count multiple edits to an existing row once.
    if !inserted.is_empty() {
        summary
            .edits
            .keys
            .retain(|key| !inserted.contains(key.as_str()));
    }
    summary.updated = summary.edits.keys.len();
    summary
}
