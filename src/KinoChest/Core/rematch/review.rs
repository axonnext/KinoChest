//! Suggested matches a person approves. Each is checked against its file, and against the rest of
//! the catalogue, before it is shown and again before it is saved.
use crate::Core::{
    imdb_data::{
        self,
        movies::{self, Evidence},
        tv,
    },
    media_identity,
    merge::{self, RecordEdits},
    models::{self, AxonCatalogRecord, AxonDirectoryCatalog, library_path},
    rematch,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(crate) enum Proposal {
    Movie(movies::Suggestion),
    Television(tv::Suggestion),
}

impl Proposal {
    pub(crate) fn key(&self) -> &str {
        match self {
            Self::Movie(s) => &s.key,
            Self::Television(s) => &s.key,
        }
    }

    pub(crate) fn is_alternative(&self) -> bool {
        match self {
            Self::Movie(s) => s.evidence == Evidence::Alternative,
            Self::Television(s) => s.is_alternative(),
        }
    }

    pub(crate) fn page(&self) -> String {
        match self {
            Self::Movie(s) => s.page(),
            Self::Television(s) => s.page(),
        }
    }

    #[cfg(test)]
    pub(crate) fn accepted(
        &self,
        catalog: &AxonDirectoryCatalog,
        now: u64,
    ) -> Option<AxonCatalogRecord> {
        match self {
            Self::Movie(s) => s.accepted(catalog, now),
            Self::Television(s) => s.accepted(catalog, now),
        }
    }
}

// File verification runs on a worker. Recheck the selected records and all
// other episode claims on the UI thread before display and again after that
// worker returns. Hidden files cannot be selected but can hold saved matches.
pub(crate) fn validated(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    proposals: impl IntoIterator<Item = Proposal>,
    now: u64,
) -> Vec<(Proposal, AxonCatalogRecord)> {
    // Each proposal reads the same immutable catalogue. Limit the temporary
    // copies of full records, then check shared claims across *all* batches.
    let mut proposals = proposals.into_iter();
    let mut accepted = Vec::new();
    // A film's shared sibling evidence is checked once per group by
    // retain_current_sets below, before any candidate leaves this function.
    let check = |proposal: &Proposal| match proposal {
        Proposal::Movie(movie) => movie.accepted_for_review(catalog, now),
        Proposal::Television(episode) => episode.accepted(catalog, now),
    };
    while proposals.size_hint().1.is_none_or(|n| n >= 128) {
        if crate::Core::resources::local_limit() == 1 {
            let mut count = 0;
            for proposal in proposals.by_ref().take(512) {
                if let Some(record) = check(&proposal) {
                    accepted.push((proposal, record));
                }
                count += 1;
            }
            if count < 512 {
                break;
            }
            continue;
        }
        let batch: Vec<_> = proposals.by_ref().take(512).collect();
        if batch.is_empty() {
            break;
        }
        let records = crate::Core::parallel::map(&batch, check);
        for (proposal, record) in batch.into_iter().zip(records) {
            if let Some(record) = record {
                accepted.push((proposal, record));
            }
        }
    }
    for proposal in proposals {
        if let Some(record) = check(&proposal) {
            accepted.push((proposal, record));
        }
    }
    movies::retain_current_sets(catalog, hidden, &mut accepted, |proposal| match proposal {
        Proposal::Movie(s) => Some(s),
        Proposal::Television(_) => None,
    });
    imdb_data::retain_consistent_matches(
        catalog.entries.values().chain(hidden.values()),
        &mut accepted,
        |proposal| match proposal {
            Proposal::Movie(_) => None,
            Proposal::Television(s) => Some(s),
        },
    );
    accepted
}

pub(crate) struct VerifiedSelection {
    pub(crate) rows: Vec<Proposal>,
    pub(crate) files: HashMap<String, Option<models::FileFingerprint>>,
}

impl VerifiedSelection {
    pub(crate) fn approved(
        self,
        catalog: &AxonDirectoryCatalog,
        hidden: &BTreeMap<String, AxonCatalogRecord>,
        now: u64,
    ) -> Vec<(Proposal, AxonCatalogRecord)> {
        // Recheck the original catalogue evidence first. Only the accepted
        // records may acquire a file number learned during verification.
        let mut approved = validated(catalog, hidden, self.rows, now);
        for (proposal, record) in &mut approved {
            if let Some(Some(stamp)) = self.files.get(proposal.key()) {
                record.set_fingerprint(*stamp);
            }
        }
        approved
    }
}

#[cfg(test)]
pub(crate) fn verify(
    root: &Path,
    drive: &str,
    rows: Vec<Proposal>,
    cancel: &AtomicBool,
) -> Result<Vec<Proposal>, String> {
    verify_selection(root, drive, rows, cancel).map(|v| v.rows)
}

pub(crate) fn verify_selection(
    root: &Path,
    drive: &str,
    mut rows: Vec<Proposal>,
    cancel: &AtomicBool,
) -> Result<VerifiedSelection, String> {
    let check = || media_identity::check_root(root, drive).map_err(|e| e.to_string());
    check()?;
    let observe = |key: &str| {
        if cancel.load(Ordering::Relaxed) || !models::valid_library_key(key) {
            return None;
        }
        let path = library_path(root, key);
        if !media_identity::plain_parent(root, &path) {
            return None;
        }
        media_identity::Identity::capture(root, &path, false)
            .ok()
            .map(|id| id.fingerprint())
    };
    let mut checked = HashMap::new();
    // Time only the disk reads. A slow drive can back off while a fast
    // drive can use spare readers. Supporting files stay lazy and share
    // observations with selected files, whether earlier or later in the list.
    if rows.len() >= 32 {
        let workers = crate::Core::resources::io_limit(root);
        let read = |p: &Proposal| observe(p.key());
        let stamps = crate::Core::parallel::ordered(&rows, workers, cancel, &read);
        for (proposal, stamp) in rows.iter().zip(stamps) {
            checked.entry(proposal.key().to_owned()).or_insert(stamp);
        }
    }
    let mut check_file = |(key, expected): (&str, &models::FileFingerprint)| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let stamp = checked.get(key).copied().unwrap_or_else(|| {
            let fp = observe(key);
            checked.insert(key.to_owned(), fp);
            fp
        });
        stamp.is_some_and(|stamp| rematch::same_file(*expected, stamp))
    };
    let mut groups = movies::VerifiedGroups::default();
    rows.retain(|proposal| match proposal {
        Proposal::Movie(s) => groups.unchanged(s, &mut check_file),
        Proposal::Television(s) => s.files().all(&mut check_file),
    });
    if cancel.load(Ordering::Relaxed) {
        rows.clear();
    }
    check()?;
    Ok(VerifiedSelection {
        rows,
        files: checked,
    })
}

/// An earlier episode joining a known show must not make its old local
/// shelf the whole show's new genre. Only update the approved files.
pub(crate) fn install_matches(
    catalog: &mut AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    approved: Vec<(Proposal, AxonCatalogRecord)>,
) -> RecordEdits {
    let shelves = approved
        .iter()
        .any(|(_, row)| row.episode_numbers().is_some())
        .then(|| merge::series_shelves(catalog));
    let mut edits = RecordEdits::default();
    for (proposal, record) in approved {
        let key = proposal.key();
        if let Some(row) = catalog.entries.get_mut(key) {
            edits.note(key, row, &record);
            *row = record;
        }
    }
    if let Some(shelves) = shelves {
        catalog.reindex_series_with_hidden(hidden);
        for key in &edits.keys {
            if let Some(row) = catalog.entries.get_mut(key)
                && let Some(group) = catalog.series_links.identity_key(row)
                && let Some(shelf) = shelves.get(&group)
                && row.shelf_genre() != shelf
            {
                row.set_shelf_genre(shelf.clone());
            }
        }
    }
    edits
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Core::{
        omdb::{self, FileFacts},
        scanner::compute_fingerprint,
    };
    use std::{
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    pub(crate) fn write_review_fixture(root: &std::path::Path, file: &str, data: &str) {
        use std::io::Write;
        let mut stream = flate2::write::GzEncoder::new(
            std::fs::File::create(root.join(file)).unwrap(),
            flate2::Compression::fast(),
        );
        stream.write_all(data.as_bytes()).unwrap();
        stream.finish().unwrap();
    }

    pub(crate) fn mixed_fixture(
        second_title: &str,
    ) -> (
        PathBuf,
        String,
        AxonDirectoryCatalog,
        &'static str,
        &'static str,
    ) {
        use crate::Core::parser::ParsedMediaFilename;
        use std::fs;

        let root = std::env::temp_dir().join(format!(
            "kinochest-mixed-review-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let drive = media_identity::root_id(&root).unwrap();
        let mut catalog = AxonDirectoryCatalog::default();
        let film = "Lichen Atlas (2017).mkv";
        let episode = "Lichen Atlas S01E02.mkv";
        for (key, number) in [(film, None), (episode, Some(2))] {
            let path = root.join(key);
            fs::write(&path, key).unwrap();
            let parsed = ParsedMediaFilename {
                title: "Lichen Atlas".into(),
                year: Some("2017".into()),
                season: number.map(|_| 1),
                episode: number,
                ..Default::default()
            };
            let facts = FileFacts::new(&path, compute_fingerprint(&path).unwrap());
            catalog
                .entries
                .insert(key.into(), omdb::unmatched_record(&parsed, facts, 100));
        }
        for (file, data) in [
            (
                "title.basics.tsv.gz",
                "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n\
              tt9800043100\tmovie\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t88\tDrama\n\
              tt9800043200\ttvSeries\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t42\tDrama\n\
              tt9800043201\ttvEpisode\tNew Paper\tNew Paper\t0\t2017\t\\N\t42\tDrama\n\
              tt9800043202\ttvEpisode\tOld Ink\tOld Ink\t0\t2017\t\\N\t42\tDrama\n\
              tt9800043203\ttvEpisode\tTheatre\tTheatre\t0\t2017\t\\N\t42\tDrama\n",
            ),
            (
                "title.episode.tsv.gz",
                "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n\
              tt9800043201\ttt9800043200\t1\t1\n\
              tt9800043202\ttt9800043200\t1\t2\n\
              tt9800043203\ttt9800043200\t1\t3\n",
            ),
            (
                "title.ratings.tsv.gz",
                "tconst\taverageRating\tnumVotes\n\
              tt9800043100\t7.3\t41\ntt9800043200\t8.1\t28\ntt9800043202\t7.6\t18\n",
            ),
        ] {
            write_review_fixture(&root, file, &data.replace("Old Ink", second_title));
        }
        (root, drive, catalog, film, episode)
    }

    #[test]
    fn selected_file_checks_reject_replacements_at_batch_edges_and_cancel_cleanly() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        crate::Core::resources::worker_limit();
        let (root, drive, catalog, _, _) = mixed_fixture("Old Ink");
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        let mut copies = Vec::new();
        for i in 0..261 {
            let mut film = found.movies[0].clone();
            film.key = format!("File-{i:04}.mkv");
            let path = root.join(&film.key);
            std::fs::write(&path, b"original").unwrap();
            film.before
                .set_fingerprint(compute_fingerprint(&path).unwrap());
            if i == 255 || i == 256 {
                std::fs::write(&path, b"replacement").unwrap();
            }
            copies.push(film);
        }
        let items = || copies.iter().cloned().map(Proposal::Movie).collect();
        let checked = verify(&root, &drive, items(), &cancel).unwrap();
        assert_eq!(checked.len(), 259);
        assert_eq!(checked[254].key(), "File-0254.mkv");
        assert_eq!(checked[255].key(), "File-0257.mkv");
        cancel.store(true, Ordering::Relaxed);
        assert!(verify(&root, &drive, items(), &cancel).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
