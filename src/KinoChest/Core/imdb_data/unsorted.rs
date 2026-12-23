//! Recover missing genres using only existing matches. An episode's own
//! identity and rating are never a source for the show's genre.
use super::*;
use crate::Core::{scores, unsorted_providers::clean_genres};

fn lacks_genre(row: &AxonCatalogRecord) -> bool {
    row.shelf_genre().trim().is_empty() && scores::missing_genre(&row.details().genre)
}

pub(crate) fn needs_genre(row: &AxonCatalogRecord) -> bool {
    row.has_match() && lacks_genre(row)
}

// A page-only match can have a different display group. Check both
// identities without borrowing another file's provider ID for a lookup.
#[derive(Default)]
struct Shows {
    groups: HashSet<String>,
    ids: HashSet<u64>,
}

impl Shows {
    fn add(&mut self, group: Option<String>, id: Option<u64>) {
        self.groups.extend(group);
        self.ids.extend(id);
    }

    fn contains(&self, group: Option<&str>, id: Option<u64>) -> bool {
        id.is_some_and(|id| self.ids.contains(&id))
            || group.is_some_and(|key| self.groups.contains(key))
    }
}

// Decide which shows already have shelves before selecting any files.
// Both passes run in bounded windows. Deliver borrowed rows in catalogue
// order so planning a lookup needs no intermediate tree of cloned keys.
fn visit_targets<'a, T: Send>(
    catalog: &'a AxonDirectoryCatalog,
    inspect: impl Fn(&'a String, &'a AxonCatalogRecord) -> T + Sync,
    accept: impl FnMut(T),
) {
    let mut regular = Shows::default();
    let mut sorted = Shows::default();
    // A clip can choose a genre only when no regular episode exists.
    // Keep just the distinct identities of clips that have a genre.
    let mut clips = HashSet::new();
    crate::Core::parallel::select(
        catalog
            .entries
            .iter()
            .filter(|(_, r)| r.episode_numbers().is_some()),
        256,
        |(key, row)| {
            let extra = crate::Core::shelf::series_extra(key);
            let shelved = !lacks_genre(row);
            if extra && !shelved {
                return None;
            }
            Some((
                catalog.series_links.key(row),
                series_rating_id(row),
                extra,
                shelved,
            ))
        },
        |(group, id, extra, shelved)| {
            if extra {
                clips.insert((group, id));
            } else {
                if shelved {
                    sorted.add(group.clone(), id);
                }
                regular.add(group, id);
            }
        },
    );
    for (group, id) in clips {
        if !regular.contains(group.as_deref(), id) {
            sorted.add(group, id);
        }
    }
    crate::Core::parallel::select(
        catalog.entries.iter(),
        256,
        |(key, row)| {
            if !needs_genre(row) {
                return None;
            }
            if row.episode_numbers().is_some() {
                let group = catalog.series_links.key(row);
                let id = series_rating_id(row);
                if sorted.contains(group.as_deref(), id)
                    || (regular.contains(group.as_deref(), id)
                        && crate::Core::shelf::series_extra(key))
                {
                    return None;
                }
            }
            Some(inspect(key, row))
        },
        accept,
    );
}

#[cfg(test)]
pub(crate) fn targets(catalog: &AxonDirectoryCatalog) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    visit_targets(
        catalog,
        |key, _| key.clone(),
        |key| {
            keys.insert(key);
        },
    );
    keys
}

pub(crate) fn remaining(catalog: &AxonDirectoryCatalog) -> usize {
    let mut count = 0;
    visit_targets(catalog, |_, _| (), |()| count += 1);
    count
}

// Some movies can be checked only with a configured TMDB token. Keep this
// distinction through confirmation even when the number of files is unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GenreLookup {
    Imdb(u64),
    TmdbOnly,
}

fn lookup(row: &AxonCatalogRecord) -> Option<GenreLookup> {
    match row {
        AxonCatalogRecord::Movie {
            imdb_id,
            imdb_url,
            tmdb_id,
            ..
        } => {
            let movie = row.movie_tmdb_id();
            if !scores::missing(tmdb_id) && movie.is_none() {
                return None;
            }
            match verified_identity(imdb_id, imdb_url)? {
                Some(id) => Some(GenreLookup::Imdb(id)),
                None => movie.map(|_| GenreLookup::TmdbOnly),
            }
        }
        AxonCatalogRecord::TvSeriesEpisode {
            series_tmdb_id,
            series_tvdb_id,
            episode_imdb_id,
            episode_imdb_url,
            ..
        } => {
            let show = series_rating_id(row)?;
            (verified_identity(episode_imdb_id, episode_imdb_url)? != Some(show)
                && [series_tmdb_id, series_tvdb_id]
                    .iter()
                    .all(|s| scores::missing(s) || crate::Core::models::native_id(s).is_some()))
            .then_some(GenreLookup::Imdb(show))
        }
    }
}

pub(crate) fn visit_lookups<'a>(
    catalog: &'a AxonDirectoryCatalog,
    mut visit: impl FnMut(&'a String, &'a AxonCatalogRecord, Option<GenreLookup>),
) {
    visit_targets(
        catalog,
        |key, row| (key, row, lookup(row)),
        |(key, row, request)| visit(key, row, request),
    );
}

fn native_ids(row: &AxonCatalogRecord) -> [&str; 4] {
    match row {
        AxonCatalogRecord::Movie { tmdb_id, .. } => [tmdb_id, "", "", ""],
        AxonCatalogRecord::TvSeriesEpisode {
            series_tmdb_id,
            series_tvdb_id,
            episode_tmdb_id,
            episode_tvdb_id,
            ..
        } => [
            series_tmdb_id,
            series_tvdb_id,
            episode_tmdb_id,
            episode_tvdb_id,
        ],
    }
}

#[derive(Default, Debug)]
pub(crate) struct Report {
    // Only retain the records that actually have an answer.
    answers: BTreeMap<String, (AxonCatalogRecord, String)>,
    pub service_failed: bool,
    pub conflicts: usize,
    pub titles_failed: bool,
}

impl Report {
    pub(crate) fn apply(self, catalog: &mut AxonDirectoryCatalog) -> Vec<String> {
        let mut changed = Vec::new();
        if self.answers.is_empty() {
            return changed;
        }
        // Recheck live evidence for every answer before applying the first
        // genre. A new shelf on one episode can affect the entire series.
        let mut approved = Vec::new();
        visit_targets(
            catalog,
            |key, row| {
                let (before, genre) = self.answers.get(key)?;
                let request = lookup(row)?;
                if row.fingerprint() != before.fingerprint()
                    || row.raw_filename() != before.raw_filename()
                    || row.file_path() != before.file_path()
                    || row.is_manual_match() != before.is_manual_match()
                    || row.episode_numbers() != before.episode_numbers()
                    || native_ids(row) != native_ids(before)
                    || Some(request) != lookup(before)
                    || rating_id(row) != rating_id(before)
                {
                    return None;
                }
                Some((key.clone(), genre.clone()))
            },
            |answer| approved.extend(answer),
        );
        for (key, genre) in approved {
            // Preserve posters, ratings and other edits made during the search.
            let row = catalog.entries.get_mut(&key).expect("checked genre target");
            match row {
                AxonCatalogRecord::Movie { details, .. }
                | AxonCatalogRecord::TvSeriesEpisode { details, .. } => details.genre = genre,
            }
            changed.push(key);
        }
        changed
    }
}

// A repeated ID with inconsistent rows, a wrong title type or missing genres must
// never be able to turn a verified identity into a guess based on its title.
#[derive(Default)]
struct ById {
    series: bool,
    seen: bool,
    genre: Option<String>,
}

impl ById {
    fn genre(&self, [_, kind, _, _, adult, _, _, _, raw]: [&[u8]; 9]) -> Option<String> {
        let correct_type = if self.series {
            matches!(kind, b"tvSeries" | b"tvMiniSeries")
        } else {
            // Multipart miniseries may have been matched as movie files.
            matches!(
                kind,
                b"movie"
                    | b"tvMovie"
                    | b"short"
                    | b"tvShort"
                    | b"video"
                    | b"tvSpecial"
                    | b"tvMiniSeries"
            )
        };
        correct_type
            .then_some(raw)
            .filter(|_| adult == b"0")
            .and_then(|s| std::str::from_utf8(s).ok())
            .filter(|s| !s.chars().any(char::is_control))
            .map(clean_genres)
            .filter(|s| !s.is_empty())
    }

    fn observe(&mut self, genre: Option<String>) {
        if !self.seen {
            self.genre = genre;
            self.seen = true;
        } else if self.genre != genre {
            self.genre = None;
        }
    }
}

pub(super) fn collect(
    catalog: &AxonDirectoryCatalog,
    cancel: &AtomicBool,
    source: impl FnOnce() -> Result<Source, String>,
    mut answers: BTreeMap<String, String>,
    service_failed: bool,
    conflicts: BTreeSet<String>,
) -> Result<SearchResults, String> {
    let active = || {
        if cancel.load(Ordering::Relaxed) {
            Err("Sorting cancelled".to_owned())
        } else {
            Ok(())
        }
    };
    active()?;
    let mut result = SearchResults::default();
    result.sorting.service_failed = service_failed;
    result.sorting.conflicts = conflicts.len();
    let mut ids: HashMap<u64, ById> = HashMap::new();
    let mut by_key = Vec::new();
    visit_lookups(catalog, |key, row, request| {
        let Some(request) = request else { return };
        if conflicts.contains(key) {
            return;
        }
        let series = row.episode_numbers().is_some();
        if !series
            && let Some(genre) = answers
                .remove(key)
                .map(|g| clean_genres(&g))
                .filter(|g| !g.is_empty())
        {
            result
                .sorting
                .answers
                .insert(key.clone(), (row.clone(), genre));
        } else if let GenreLookup::Imdb(id) = request {
            let request = ids.entry(id).or_insert_with(|| ById {
                series,
                ..Default::default()
            });
            if request.series != series {
                // Contradictory media types for a single ID. Reject both.
                request.seen = true;
                request.genre = None;
            }
            by_key.push((key, row, id));
        }
    });
    active()?;
    if ids.is_empty() {
        return Ok(result);
    }
    // A single title.basics stream supplies all remaining genres by ID.
    let read = source().and_then(|s| {
        s.read(BASICS, cancel, |reader| {
            batches::<9>(reader, HEADER, |rows| {
                let (saw_data, genres) = rows.parse(|fields, out| {
                    if let Some(id) = title_number(fields[0])
                        && let Some(item) = ids.get(&id)
                    {
                        out.push((id, item.genre(fields)));
                    }
                    true
                });
                for (id, genre) in genres.into_iter().flatten() {
                    ids.get_mut(&id).unwrap().observe(genre);
                }
                saw_data
            })
        })
    });
    active()?;
    if let Err(why) = read {
        // Reject the entire incomplete title stream. Independently verified
        // replies from configured providers can still be saved.
        if result.sorting.answers.is_empty() {
            return Err(why);
        }
        result.sorting.titles_failed = true;
        return Ok(result);
    }
    for (key, row, id) in by_key {
        if let Some(genre) = &ids[&id].genre {
            result
                .sorting
                .answers
                .insert(key.clone(), (row.clone(), genre.clone()));
        }
    }
    active()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        omdb::{FileFacts, unmatched_record},
        parser::ParsedMediaFilename,
    };
    use std::io::Write;

    fn local(episode: Option<u32>) -> AxonCatalogRecord {
        unmatched_record(
            &ParsedMediaFilename {
                title: "North Road".into(),
                season: episode.map(|_| 1),
                episode,
                ..Default::default()
            },
            FileFacts::new(Path::new("North Road.mkv"), Default::default()),
            0,
        )
    }

    fn tv(number: u32, show: &str, page: &str) -> AxonCatalogRecord {
        let mut row = local(Some(number));
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            episode_imdb_id,
            details,
            series_imdb_rating,
            ..
        } = &mut row
        {
            *series_imdb_id = show.to_string();
            *series_imdb_url = page.to_string();
            *episode_imdb_id = format!("tt98760{number:02}");
            details.imdb_rating = "7.5".to_string();
            *series_imdb_rating = "8.1".to_string();
        }
        row
    }

    #[test]
    fn unmatched_and_episode_only_rows_never_trigger_a_title_search() {
        let mut library = AxonDirectoryCatalog::default();
        library.entries.insert("film".into(), local(None));
        library.entries.insert("tv".into(), local(Some(1)));
        library.entries.insert("only".into(), tv(2, "", ""));
        library.reindex_series();
        assert_eq!(targets(&library), BTreeSet::from(["only".to_string()]));
        let before = library.entries.clone();
        let found = collect(
            &library,
            &AtomicBool::new(false),
            || panic!("no title file is needed"),
            BTreeMap::from([
                ("film".into(), "Drama".into()),
                ("only".into(), "Action".into()),
            ]),
            false,
            BTreeSet::new(),
        )
        .unwrap();
        assert!(found.movies.is_empty() && found.television.is_empty() && found.ratings.is_none());
        assert!(found.sorting.apply(&mut library).is_empty());
        assert_eq!(library.entries, before);
    }

    #[test]
    fn an_extras_genre_does_not_block_or_replace_the_real_episode_repair() {
        let mut library = AxonDirectoryCatalog::default();
        let mut trailer = tv(1, "", "https://www.imdb.com/title/tt9876101/");
        trailer.set_file_path("North Road.S01E01-trailer.mkv".into());
        trailer.set_shelf_genre("Mystery".into());
        let episode = tv(2, "tt9876101", "");
        library
            .entries
            .insert("Extras/North Road.S01E01.mkv".into(), trailer.clone());
        library.entries.insert("b".into(), episode.clone());
        library.reindex_series();
        let shelf = |library: &AxonDirectoryCatalog| {
            crate::Core::shelf::series_shelf(&library.entries.iter().collect::<Vec<_>>())
        };
        assert_eq!(shelf(&library), crate::Core::shelf::UNSORTED_SHELF);
        assert_eq!(targets(&library), BTreeSet::from(["b".into()]));
        let repair = Report {
            answers: BTreeMap::from([("b".into(), (episode, "Drama".into()))]),
            ..Default::default()
        };
        assert_eq!(repair.apply(&mut library), ["b"]);
        assert_eq!(library.entries["Extras/North Road.S01E01.mkv"], trailer);
        assert_eq!(shelf(&library), "Drama");
        assert!(targets(&library).is_empty());
    }

    #[test]
    fn shelf_evidence_crosses_windows_and_every_episode_is_checked_before_applying_genres() {
        crate::Core::resources::worker_limit();
        let mut library = AxonDirectoryCatalog::default();
        let mut trailer = tv(1, "", "https://www.imdb.com/title/tt9876101/");
        trailer.set_shelf_genre("Comedy".into());
        library.entries.insert("Extras/First.mkv".into(), trailer);
        let episode = tv(2, "tt9876101", "");
        let mut report = Report::default();
        let count = crate::Core::parallel::ROW_BATCH + 9;
        for n in 0..count {
            let key = format!("North Road/S01E{n:05}.mkv");
            library.entries.insert(key.clone(), episode.clone());
            if [0, 1, count - 1].contains(&n) {
                report
                    .answers
                    .insert(key, (episode.clone(), "Drama".into()));
            }
        }
        library.reindex_series();
        assert_eq!(remaining(&library), count);
        let mut last = episode;
        last.set_shelf_genre("History".into());
        library.entries.insert("Z-last.mkv".into(), last);
        assert_eq!(remaining(&library), 0);
        library.entries.remove("Z-last.mkv");
        library
            .entries
            .get_mut("North Road/S01E00001.mkv")
            .unwrap()
            .set_manual_match(true);
        let expected = [
            "North Road/S01E00000.mkv".to_string(),
            format!("North Road/S01E{:05}.mkv", count - 1),
        ];
        assert_eq!(report.apply(&mut library), expected);
        assert_eq!(remaining(&library), 0);
        assert_eq!(library.entries["Extras/First.mkv"].shelf_genre(), "Comedy");
    }

    #[test]
    fn a_trailer_only_repair_is_rechecked_when_a_regular_episode_arrives() {
        let mut library = AxonDirectoryCatalog::default();
        let mut trailer = tv(1, "tt9876101", "");
        trailer.set_file_path("North Road.S01E01-trailer.mkv".into());
        library
            .entries
            .insert("North Road.S01E01-trailer.mkv".into(), trailer.clone());
        library.reindex_series();
        let repair = || Report {
            answers: BTreeMap::from([(
                "North Road.S01E01-trailer.mkv".into(),
                (trailer.clone(), "Mystery".into()),
            )]),
            ..Default::default()
        };
        assert_eq!(
            targets(&library),
            BTreeSet::from(["North Road.S01E01-trailer.mkv".into()])
        );
        let pending = repair();
        let mut alone = library.clone();
        assert_eq!(
            repair().apply(&mut alone),
            ["North Road.S01E01-trailer.mkv"]
        );
        library
            .entries
            .insert("episode".into(), tv(2, "tt9876101", ""));
        library.reindex_series();
        assert_eq!(targets(&library), BTreeSet::from(["episode".into()]));
        assert!(pending.apply(&mut library).is_empty());
        assert_eq!(library.entries["North Road.S01E01-trailer.mkv"], trailer);
    }

    #[test]
    fn only_a_verified_series_can_fill_an_empty_tv_shelf() {
        let mut library = AxonDirectoryCatalog::default();
        let page = "https://www.imdb.com/title/tt9876101/";
        library.entries.insert("a".into(), tv(1, "", page));
        library.entries.insert("b".into(), tv(2, "tt9876101", ""));
        library
            .entries
            .insert("wrong".into(), tv(3, "tt9876102", ""));
        library
            .entries
            .insert("conflict".into(), tv(4, "tt9876103", page));
        library
            .entries
            .insert("duplicate".into(), tv(5, "tt9876005", ""));
        library.reindex_series();
        let dir = std::env::temp_dir().join(format!(
            "kinochest-tv-genre-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(HEADER).unwrap();
        gz.write_all(
            b"\ntt9876101\ttvSeries\tNorth Road\tNorth Road\t0\t2023\t\\N\t55\tDrama,Mystery\n\
            tt9876001\ttvEpisode\tPilot\tPilot\t0\t2023\t\\N\t55\tHistory\n\
            tt9876102\tmovie\tNorth Road\tNorth Road\t0\t2023\t\\N\t90\tComedy\n\
            tt9876103\ttvMiniSeries\tNorth Road\tNorth Road\t0\t2023\t2023\t55\tAction\n\
            tt9876005\ttvSeries\tNorth Road\tNorth Road\t0\t2023\t\\N\t55\tHorror\n",
        )
        .unwrap();
        std::fs::write(dir.join(BASICS), gz.finish().unwrap()).unwrap();
        let read = || {
            collect(
                &library,
                &AtomicBool::new(false),
                || Ok(Source::Directory(dir.clone())),
                BTreeMap::new(),
                false,
                BTreeSet::new(),
            )
            .unwrap()
            .sorting
        };
        let pending = read();
        let current = read();
        std::fs::remove_dir_all(dir).unwrap();

        let mut chosen = library.clone();
        chosen
            .entries
            .get_mut("b")
            .unwrap()
            .set_shelf_genre("Favourites".into());
        assert!(!targets(&chosen).contains("a"));
        assert!(pending.apply(&mut chosen).is_empty());
        let mut expected = library.entries.clone();
        for key in ["a", "b"] {
            if let AxonCatalogRecord::TvSeriesEpisode { details, .. } =
                expected.get_mut(key).unwrap()
            {
                details.genre = "Drama, Mystery".into();
            }
        }
        assert_eq!(current.apply(&mut library), ["a", "b"]);
        assert_eq!(library.entries, expected);
        library.entries.insert("c".into(), tv(6, "tt9876101", ""));
        assert!(!targets(&library).contains("c"));
    }
}
