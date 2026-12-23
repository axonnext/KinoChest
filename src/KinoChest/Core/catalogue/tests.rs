//! The catalogue as the desktop app uses it: one readable AXON Next document per library in the
//! catalogue folder, read and written whole.

use crate::Core::{
    catalogue::{self, CATALOGUE_FOLDER, CatalogUpdate, Catalogue, document_options},
    models::{
        AxonCatalogRecord, AxonDirectoryCatalog, ExtendedDetails, FileFingerprint, PosterKind,
        library_path,
    },
    omdb::{FileFacts, unmatched_record},
    parallel,
    parser::parse_video_path,
};
use serde_axon::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct Fixture(PathBuf);

impl Fixture {
    pub(crate) fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "kinochest-catalogue-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub(crate) fn folder(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir(&path).unwrap();
        path
    }

    pub(crate) fn open(&self) -> Catalogue {
        let path = self.0.join(CATALOGUE_FOLDER);
        let catalogue = Catalogue::open(&path).unwrap();
        assert_eq!(catalogue.path(), path);
        catalogue
    }

    /// The document of the library at `folder`.
    fn document(&self, folder: &Path) -> PathBuf {
        self.open().library_file(folder).unwrap()
    }

    fn text(&self, folder: &Path) -> String {
        std::fs::read_to_string(self.document(folder)).unwrap()
    }

    fn write(&self, folder: &Path, text: &str) {
        std::fs::write(self.document(folder), text).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn record(folder: &Path, key: &str) -> AxonCatalogRecord {
    let path = library_path(folder, key);
    let facts = FileFacts::new(
        &path,
        FileFingerprint {
            size_bytes: 4_294_967_297,
            modified_unix_secs: 1_765_432_101,
            modified_subsec_nanos: 123_456_700,
            object: None,
        },
    );
    unmatched_record(&parse_video_path(&path, Some(folder)), facts, 0)
}

pub(crate) const MOVIE: &str = "Films/Éclat.2025.mkv";
pub(crate) const EPISODE: &str = "Marigold/Marigold.S02E03.mkv";

pub(crate) fn library(folder: &Path, identity: &str) -> AxonDirectoryCatalog {
    let mut episode = record(folder, EPISODE);
    assert_eq!(episode.episode_numbers(), Some((Some(2), 3)));
    episode.set_manual_match(true);
    episode.set_shelf_genre("Comédie".into());
    episode.set_added_unix_secs(1_765_432_222);
    episode.set_poster_url("https://example.invalid/show.jpg".into());
    let mut movie = record(folder, MOVIE);
    movie.set_poster_url("https://example.invalid/movie.jpg".into());
    AxonDirectoryCatalog {
        library_root: folder.to_str().unwrap().to_owned(),
        root_identity: identity.to_owned(),
        entries: BTreeMap::from([(MOVIE.into(), movie), (EPISODE.into(), episode)]),
        ..Default::default()
    }
}

fn patch(catalog: &AxonDirectoryCatalog, key: &str) -> CatalogUpdate {
    let mut row = catalog.entries[key].clone();
    row.set_watched(true);
    CatalogUpdate {
        library_root: catalog.library_root.clone(),
        root_identity: catalog.root_identity.clone(),
        entries: Arc::new(BTreeMap::from([(key.to_owned(), row)])),
        amendments: None,
        complete: false,
    }
}

/// `text` with the node of the video at `key` passed through `edit`.
fn edit_video(text: &str, key: &str, edit: impl FnOnce(&str) -> String) -> String {
    let quoted = format!("\"{key}\"\n");
    let mut from = 0;
    let at = loop {
        let found = from
            + text[from..]
                .find(&quoted)
                .expect("the video is in the document");
        let line = text[..found].rfind('\n').unwrap() + 1;
        if text[line..found].trim_start().starts_with("file:") {
            break found;
        }
        from = found + 1;
    };
    let start = text[..at]
        .rfind("\n  movie{")
        .max(text[..at].rfind("\n  episode{"))
        .unwrap();
    let end = at + text[at..].find("\n  }").unwrap() + "\n  }".len();
    format!(
        "{}{}{}",
        &text[..start],
        edit(&text[start..end]),
        &text[end..]
    )
}

/// `node` with its first line for the field `name` giving `value` instead.
fn set_field(node: &str, name: &str, value: &str) -> String {
    let mut found = false;
    let lines: Vec<String> = node
        .split('\n')
        .map(|line| {
            let trimmed = line.trim_start();
            if !found && trimmed.starts_with(&format!("{name}:")) {
                found = true;
                format!("{}{name}: {value}", &line[..line.len() - trimmed.len()])
            } else {
                line.to_owned()
            }
        })
        .collect();
    assert!(found, "no {name} field in {node}");
    lines.join("\n")
}

#[test]
fn watched_edits_after_restart_stay_in_their_library_and_leave_other_videos_alone() {
    let files = Fixture::new();
    let first = files.folder("Videos");
    let second = files.folder("Videos 2");
    let mut a = library(&first, "drive-a");
    let b = library(&second, "drive-b");
    {
        let catalogue = files.open();
        assert!(!catalogue.load(&first).unwrap().on_disk);
        catalogue.save(&CatalogUpdate::full(a.clone())).unwrap();
        catalogue.save(&CatalogUpdate::full(b.clone())).unwrap();
    }
    {
        let catalogue = files.open();
        let loaded = catalogue.load(&first).unwrap();
        assert!(loaded.on_disk);
        assert_eq!(loaded.catalog.root_identity, a.root_identity);
        assert_eq!(loaded.catalog.entries, a.entries);
        catalogue.save(&patch(&loaded.catalog, EPISODE)).unwrap();
        a.entries.get_mut(EPISODE).unwrap().set_watched(true);
    }
    let catalogue = files.open();
    assert_eq!(catalogue.load(&first).unwrap().catalog.entries, a.entries);
    assert_eq!(catalogue.load(&second).unwrap().catalog.entries, b.entries);
    assert_eq!(
        catalogue.load(&second).unwrap().catalog.root_identity,
        b.root_identity
    );
}

#[cfg(windows)]
#[test]
fn ordinary_and_verbatim_paths_share_one_library_and_pending_edits() {
    let files = Fixture::new();
    let folder = files.folder("Films").canonicalize().unwrap();
    let full = folder.to_str().unwrap();
    let ordinary = if let Some(rest) = full.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        full.strip_prefix(r"\\?\").unwrap().to_owned()
    };
    let alias = PathBuf::from(format!(
        "{}/",
        ordinary.replace('\\', "/").to_ascii_uppercase()
    ));
    let original = library(&folder, "drive");
    files
        .open()
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    {
        let catalogue = files.open();
        assert_eq!(
            catalogue.library_file(&alias).unwrap(),
            catalogue.library_file(&folder).unwrap()
        );
        let mut loaded = catalogue.load(&alias).unwrap().catalog;
        assert_eq!(loaded.entries, original.entries);
        patch(&original, MOVIE).overlay(&mut loaded).unwrap();
        assert_eq!(catalogue.save(&patch(&loaded, MOVIE)), Ok(1));
    }
    let catalogue = files.open();
    assert!(catalogue.load(&folder).unwrap().catalog.entries[MOVIE].is_watched());
    assert_eq!(
        catalogue
            .save(&CatalogUpdate::full(library(&alias, "drive")))
            .unwrap(),
        2
    );
    assert!(!catalogue.load(&folder).unwrap().catalog.entries[MOVIE].is_watched());
}

#[cfg(unix)]
#[test]
fn a_linked_catalogue_folder_or_document_is_never_followed() {
    use std::os::unix::fs::symlink;
    let files = Fixture::new();
    let elsewhere = files.folder("Elsewhere");
    let path = files.0.join(CATALOGUE_FOLDER);
    symlink(&elsewhere, &path).unwrap();
    assert!(Catalogue::open(&path).is_err());
    std::fs::remove_file(&path).unwrap();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    let document = catalogue.library_file(&folder).unwrap();
    let target = files.0.join("target.axn2");
    symlink(&target, &document).unwrap();
    // A redirected document can still own posters. Do not drop its references.
    let posters = [(
        PosterKind::Movie,
        "https://example.invalid/movie.jpg".into(),
    )];
    assert!(catalogue.referenced_posters(&posters).is_none());
    assert!(Catalogue::check_folder(catalogue.path()).is_err());
    assert!(
        catalogue
            .load(&folder)
            .unwrap_err()
            .contains("not a regular file")
    );
    assert!(
        catalogue
            .save(&CatalogUpdate::full(original.clone()))
            .is_err()
    );
    assert!(!target.exists());
    std::fs::write(&target, "kept").unwrap();
    assert!(catalogue.load(&folder).is_err());
    assert!(catalogue.save(&CatalogUpdate::full(original)).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
    assert!(
        std::fs::symlink_metadata(&document)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn invalid_fractional_timestamps_cannot_enter_the_catalogue_or_pending_overlay() {
    let files = Fixture::new();
    let folder = files.folder("Videos");
    let catalogue = files.open();
    let mut original = library(&folder, "drive");
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let mut invalid = original.clone();
    let row = invalid.entries.get_mut(MOVIE).unwrap();
    let mut fp = *row.fingerprint();
    fp.modified_subsec_nanos = 1_000_000_000;
    row.set_fingerprint(fp);
    let update = CatalogUpdate::full(invalid);
    assert!(update.overlay(&mut original).is_err());
    assert!(catalogue.save(&update).is_err());
    assert_eq!(
        catalogue.load(&folder).unwrap().catalog.entries,
        original.entries
    );
}

#[test]
fn rejected_writes_leave_the_previous_document_and_poster_references_intact() {
    let files = Fixture::new();
    let folder = files.folder("Videos");
    let original = library(&folder, "drive-a");
    let posters = BTreeSet::from([
        (
            PosterKind::Movie,
            "https://example.invalid/movie.jpg".to_string(),
        ),
        (
            PosterKind::Show,
            "https://example.invalid/show.jpg".to_string(),
        ),
    ]);
    {
        let catalogue = files.open();
        assert!(catalogue.save(&patch(&original, MOVIE)).is_err());
        assert!(!catalogue.load(&folder).unwrap().on_disk);
        assert!(!catalogue.library_file(&folder).unwrap().exists());
        catalogue
            .save(&CatalogUpdate::full(original.clone()))
            .unwrap();
        let saved = files.text(&folder);

        let mut stale = patch(&original, MOVIE);
        stale.root_identity = "drive-b".into();
        assert!(catalogue.save(&stale).is_err());

        // A later row in this batch belongs to a file replaced since the edit.
        let mut batch = patch(&original, MOVIE);
        let mut replaced = original.entries[EPISODE].clone();
        let mut fingerprint = *replaced.fingerprint();
        fingerprint.size_bytes += 1;
        replaced.set_fingerprint(fingerprint);
        Arc::make_mut(&mut batch.entries).insert(EPISODE.into(), replaced);
        assert!(catalogue.save(&batch).is_err());
        assert_eq!(
            catalogue.load(&folder).unwrap().catalog.entries,
            original.entries
        );

        let mut absent = patch(&original, MOVIE);
        let key = "Videos/New.mkv";
        Arc::make_mut(&mut absent.entries).insert(key.into(), record(&folder, key));
        assert!(catalogue.save(&absent).is_err());

        let mut broken = original.clone();
        broken
            .entries
            .get_mut(MOVIE)
            .unwrap()
            .set_poster_url(String::new());
        let row = broken.entries.remove(EPISODE).unwrap();
        broken.entries.insert("Z/../outside.mkv".to_owned(), row);
        assert!(catalogue.save(&CatalogUpdate::full(broken)).is_err());
        assert_eq!(files.text(&folder), saved);
    }
    let catalogue = files.open();
    let reloaded = catalogue.load(&folder).unwrap();
    assert_eq!(reloaded.catalog.root_identity, original.root_identity);
    assert_eq!(reloaded.catalog.entries, original.entries);
    assert_eq!(catalogue.poster_urls().unwrap(), posters);
}

#[test]
fn partial_edits_cannot_move_metadata_between_files_with_identical_fingerprints() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let movie = &original.entries[MOVIE];
    let episode = &original.entries[EPISODE];
    assert_eq!(movie.fingerprint(), episode.fingerprint());

    let mut wrong_path = episode.clone();
    wrong_path.set_file_path(movie.file_path().into());
    let mut wrong_name = episode.clone();
    wrong_name.set_raw_filename(movie.raw_filename().into());
    for wrong in [wrong_path, wrong_name, movie.clone()] {
        let mut update = patch(&original, MOVIE);
        Arc::make_mut(&mut update.entries).insert(EPISODE.into(), wrong);
        let mut loaded = catalogue.load(&folder).unwrap().catalog;
        assert!(update.overlay(&mut loaded).is_err());
        assert_eq!(loaded.entries, original.entries);
        assert!(catalogue.save(&update).is_err());
        assert_eq!(
            catalogue.load(&folder).unwrap().catalog.entries,
            original.entries
        );
    }
    // A valid retry still saves, and replaying it changes nothing.
    let correct = patch(&original, MOVIE);
    assert_eq!(catalogue.save(&correct), Ok(1));
    let saved = files.text(&folder);
    assert_eq!(catalogue.save(&correct), Ok(0));
    assert_eq!(files.text(&folder), saved);
    drop(catalogue);
    let loaded = files.open().load(&folder).unwrap().catalog;
    assert!(loaded.entries[MOVIE].is_watched());
    assert_eq!(loaded.entries[EPISODE], *episode);
}

#[test]
fn a_library_beyond_the_default_axon_limits_reads_and_saves() {
    // The parser's defaults allow 1,048,576 values in a document: about 50,000 videos laid out
    // as KinoChest writes them. A library's document may hold far more.
    let options = document_options();
    assert!(options.limits.max_values >= 1 << 28);
    assert!(options.limits.max_container >= 1 << 26);
    assert!(options.limits.max_input >= 1 << 30);
    let many = "0 ".repeat(1_100_000);
    let list = format!("[{many}]");
    assert!(serde_axon::from_str_value(&list).is_err());
    assert!(serde_axon::from_str_value_with(&list, options).is_ok());

    const VIDEOS: usize = 2_000;
    let files = Fixture::new();
    let folder = files.folder("Archive");
    let mut catalog = AxonDirectoryCatalog {
        library_root: folder.to_str().unwrap().to_owned(),
        root_identity: "drive".into(),
        ..Default::default()
    };
    for n in 0..VIDEOS {
        let key = format!("Feature {n:04}.mkv");
        let movie = record(&folder, &key);
        catalog.entries.insert(key, movie);
    }
    let catalogue = files.open();
    assert_eq!(
        catalogue.save(&CatalogUpdate::full(catalog.clone())),
        Ok(VIDEOS)
    );
    let mut loaded = catalogue.load(&folder).unwrap().catalog;
    assert_eq!(loaded.entries, catalog.entries);
    const KEY: &str = "Feature 1037.mkv";
    assert_eq!(catalogue.save(&patch(&loaded, KEY)), Ok(1));
    loaded.entries.get_mut(KEY).unwrap().set_watched(true);
    assert_eq!(
        files.open().load(&folder).unwrap().catalog.entries,
        loaded.entries
    );
}

#[test]
fn a_scan_and_a_watched_toggle_count_only_the_affected_videos() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let catalogue = files.open();
    let initial = library(&folder, "first");
    let records = CatalogUpdate::full(initial.clone());
    assert_eq!(catalogue.save(&records), Ok(2));
    assert_eq!(catalogue.save(&records), Ok(0));

    let update = patch(&initial, MOVIE);
    assert_eq!(catalogue.save(&update), Ok(1));
    assert_eq!(catalogue.save(&update), Ok(0));

    let mut rescanned = catalogue.load(&folder).unwrap().catalog;
    rescanned.entries.remove(EPISODE);
    assert_eq!(
        catalogue.save(&CatalogUpdate::full(rescanned.clone())),
        Ok(1)
    );
    assert_eq!(
        catalogue.load(&folder).unwrap().catalog.entries,
        rescanned.entries
    );
    assert_eq!(
        catalogue.poster_urls().unwrap(),
        BTreeSet::from([(
            PosterKind::Movie,
            "https://example.invalid/movie.jpg".to_owned()
        )])
    );
}

#[test]
fn shared_posters_remain_referenced_until_the_last_reference_is_gone() {
    let files = Fixture::new();
    let first = files.folder("First");
    let second = files.folder("Second");
    let mut a = library(&first, "a");
    let mut b = library(&second, "b");
    {
        let catalogue = files.open();
        catalogue.save(&CatalogUpdate::full(a.clone())).unwrap();
        catalogue.save(&CatalogUpdate::full(b.clone())).unwrap();
        a.entries.clear();
        catalogue.save(&CatalogUpdate::full(a)).unwrap();
    }
    let catalogue = files.open();
    assert_eq!(catalogue.poster_urls().unwrap().len(), 2);
    let empty = catalogue.load(&first).unwrap();
    assert!(empty.on_disk && empty.catalog.entries.is_empty());
    b.entries.clear();
    catalogue.save(&CatalogUpdate::full(b)).unwrap();
    assert!(catalogue.poster_urls().unwrap().is_empty());
}

#[test]
fn posters_shared_within_and_across_libraries_stay_wanted_until_none_shows_them() {
    let files = Fixture::new();
    let first = files.folder("Films A");
    let second = files.folder("Films B");
    let mut a = library(&first, "a");
    let b = library(&second, "b");
    let url = a.entries[MOVIE].poster_url().to_owned();
    let copy = "Copy.mkv";
    let mut second_copy = record(&first, copy);
    second_copy.set_poster_url(url.clone());
    a.entries.insert(copy.into(), second_copy);
    let query = [(PosterKind::Movie, url.clone())];
    let wanted = Some(BTreeSet::from(query.clone()));
    let catalogue = files.open();
    catalogue.save(&CatalogUpdate::full(a.clone())).unwrap();
    catalogue.save(&CatalogUpdate::full(b.clone())).unwrap();
    let mut change = patch(&a, MOVIE);
    Arc::make_mut(&mut change.entries)
        .get_mut(MOVIE)
        .unwrap()
        .set_poster_url(String::new());
    assert_eq!(catalogue.save(&change), Ok(1));
    assert_eq!(catalogue.referenced_posters(&query), wanted);
    let mut scanned = catalogue.load(&first).unwrap().catalog;
    scanned.entries.remove(copy);
    assert_eq!(catalogue.save(&CatalogUpdate::full(scanned)), Ok(1));
    // Another library still shows it.
    assert_eq!(catalogue.referenced_posters(&query), wanted);
    let mut last = patch(&b, MOVIE);
    Arc::make_mut(&mut last.entries)
        .get_mut(MOVIE)
        .unwrap()
        .set_poster_url(String::new());
    assert_eq!(catalogue.save(&last), Ok(1));
    assert_eq!(catalogue.referenced_posters(&query), Some(BTreeSet::new()));
    assert_eq!(
        files.open().referenced_posters(&query),
        Some(BTreeSet::new())
    );
}

#[test]
fn poster_cleanup_recognises_capitalised_catalogue_extensions() {
    let files = Fixture::new();
    let folder = files.folder("Library");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(library(&folder, "drive")))
        .unwrap();
    let expected = catalogue.poster_urls().unwrap();
    assert_eq!(expected.len(), 2);
    let document = catalogue.library_file(&folder).unwrap();
    std::fs::rename(document, catalogue.path().join("Library.AXN2")).unwrap();
    assert_eq!(files.open().poster_urls(), Some(expected));
}

#[test]
fn posters_are_worked_out_again_when_a_document_changes_outside_kinochest() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(library(&folder, "drive")))
        .unwrap();
    let movie = (
        PosterKind::Movie,
        "https://example.invalid/movie.jpg".to_owned(),
    );
    assert_eq!(
        catalogue.referenced_posters(std::slice::from_ref(&movie)),
        Some(BTreeSet::from([movie.clone()]))
    );
    // Changed by hand while KinoChest runs: the same length, another address.
    let text = files.text(&folder);
    let edited = text.replace(
        "https://example.invalid/movie.jpg",
        "https://example.invalid/movie.png",
    );
    assert_eq!(edited.len(), text.len());
    files.write(&folder, &edited);
    assert_eq!(
        catalogue.referenced_posters(std::slice::from_ref(&movie)),
        Some(BTreeSet::new())
    );
    // A document that can no longer be read stops the cleanup altogether.
    files.write(&folder, "kinochest/library{");
    assert_eq!(
        catalogue.referenced_posters(std::slice::from_ref(&movie)),
        None
    );
}

#[test]
fn poster_cleanup_queries_only_the_requested_kinds_and_urls() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(library(&folder, "drive")))
        .unwrap();
    let movie = "https://example.invalid/movie.jpg";
    let candidates = [
        (PosterKind::Movie, format!(" {movie} ")),
        (PosterKind::Movie, movie.into()),
        (PosterKind::Show, movie.into()),
        (PosterKind::Show, String::new()),
        (
            PosterKind::Show,
            "https://example.invalid/unused.jpg".into(),
        ),
    ];
    assert_eq!(
        catalogue.referenced_posters(&candidates),
        Some(BTreeSet::from([(PosterKind::Movie, movie.to_owned())]))
    );
    assert_eq!(catalogue.referenced_posters(&[]), Some(BTreeSet::new()));
}

#[test]
fn full_saves_and_pending_snapshots_require_matching_record_paths() {
    let files = Fixture::new();
    let folder = files.folder("Library");
    let other = files.folder("Other");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let before = catalogue.poster_urls().unwrap();

    let mut wrong_name = original.entries[EPISODE].clone();
    wrong_name.set_raw_filename("Another.mkv".into());
    for invalid in [
        wrong_name,
        original.entries[MOVIE].clone(),
        record(&other, EPISODE),
        record(&folder, "Season/Marigold.S02E03.mkv"),
    ] {
        let mut updated = original.clone();
        updated.entries.remove(MOVIE);
        updated.entries.insert(EPISODE.into(), invalid);
        let update = CatalogUpdate::full(updated);
        let mut pending = original.clone();
        assert!(update.overlay(&mut pending).is_err());
        assert_eq!(pending, original);
        assert!(catalogue.save(&update).is_err());
        assert_eq!(catalogue.poster_urls().unwrap(), before);
        assert_eq!(
            catalogue.load(&folder).unwrap().catalog.entries,
            original.entries
        );
    }

    // An offline or remounted drive with the same library path is valid.
    std::fs::remove_dir(&folder).unwrap();
    let mut remounted = original.clone();
    remounted.root_identity = "reconnected".into();
    assert_eq!(catalogue.save(&CatalogUpdate::full(remounted)), Ok(0));
    assert_eq!(
        catalogue.load(&folder).unwrap().catalog.root_identity,
        "reconnected"
    );
}

#[test]
fn a_pending_edit_overlays_the_latest_records_after_a_library_switch() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let mut loaded = library(&folder, "drive");
    let change = patch(&loaded, MOVIE);
    loaded.entries.get_mut(EPISODE).unwrap().set_watched(true);
    change.overlay(&mut loaded).unwrap();
    assert!(loaded.entries[MOVIE].is_watched());
    assert!(loaded.entries[EPISODE].is_watched());
    let mut fresh = loaded.clone();
    fresh.entries.remove(MOVIE);
    CatalogUpdate::full(fresh.clone())
        .overlay(&mut loaded)
        .unwrap();
    assert_eq!(fresh.entries, loaded.entries);
}

#[test]
fn a_rejected_pending_batch_never_changes_the_loaded_library() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let other = files.folder("Shows");
    let original = library(&folder, "drive");
    let mut change = patch(&original, MOVIE);
    let mut episode = original.entries[EPISODE].clone();
    episode.set_watched(true);
    Arc::make_mut(&mut change.entries).insert(EPISODE.into(), episode);

    let rejected = |update: &CatalogUpdate, mut loaded: AxonDirectoryCatalog| {
        loaded.reindex_series();
        let before = loaded.clone();
        assert!(update.overlay(&mut loaded).is_err());
        assert_eq!(loaded, before);
    };
    rejected(&change, library(&other, "drive"));
    rejected(&change, library(&folder, "replacement"));
    rejected(
        &CatalogUpdate::full(original.clone()),
        library(&other, "drive"),
    );

    // The movie sorts before the episode. Its valid edit must also be rolled back.
    let mut changed = original.clone();
    let row = changed.entries.get_mut(EPISODE).unwrap();
    let mut fingerprint = *row.fingerprint();
    fingerprint.modified_unix_secs += 1;
    row.set_fingerprint(fingerprint);
    rejected(&change, changed.clone());
    changed.entries.remove(EPISODE);
    rejected(&change, changed);

    let mut invalid = original.clone();
    let row = invalid.entries.remove(EPISODE).unwrap();
    invalid.entries.insert("../outside.mkv".into(), row);
    rejected(&CatalogUpdate::full(invalid), original);
}

#[test]
fn each_library_has_a_document_of_its_own_named_after_its_folder() {
    let files = Fixture::new();
    let first = files.folder("Videos");
    let second = files.folder("Videos 2");
    let third = files.folder("Ça & ço");
    let catalogue = files.open();
    let mut names = BTreeSet::new();
    // On Windows, where a folder's name ignores case, the document's name is in lower case, the
    // same for every spelling of the folder.
    let stem = |name: &str| {
        if cfg!(windows) {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    };
    for (folder, stem) in [
        (&first, stem("Videos-")),
        (&second, stem("Videos-2-")),
        (&third, stem("Ça-ço-")),
    ] {
        let path = catalogue.library_file(folder).unwrap();
        assert_eq!(path.parent(), Some(catalogue.path()));
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let hash = name
            .strip_prefix(stem.as_str())
            .and_then(|rest| rest.strip_suffix(".axn2"))
            .unwrap_or_else(|| panic!("{name}"));
        assert!(
            hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "{name}"
        );
        catalogue
            .save(&CatalogUpdate::full(library(folder, "drive")))
            .unwrap();
        assert!(path.is_file());
        names.insert(name);
    }
    assert_eq!(names.len(), 3);
    assert_eq!(std::fs::read_dir(catalogue.path()).unwrap().count(), 3);
    // The same folder spelt with a trailing separator is the same library.
    let spelt = PathBuf::from(format!("{}/", first.display()));
    assert_eq!(
        catalogue.library_file(&spelt).unwrap(),
        catalogue.library_file(&first).unwrap()
    );
    #[cfg(unix)]
    assert!(
        catalogue
            .library_file(Path::new("/"))
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("library-")
    );
    // An empty library still has its document.
    let empty = AxonDirectoryCatalog {
        library_root: second.to_str().unwrap().to_owned(),
        root_identity: "drive".into(),
        ..Default::default()
    };
    assert_eq!(catalogue.save(&CatalogUpdate::full(empty)), Ok(2));
    let loaded = catalogue.load(&second).unwrap();
    assert!(loaded.on_disk && loaded.catalog.entries.is_empty());
}

#[test]
fn the_document_is_readable_axon_next_with_a_node_for_each_video() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    files
        .open()
        .save(&CatalogUpdate::full(library(&folder, "drive")))
        .unwrap();
    let text = files.text(&folder);
    assert!(
        text.starts_with("axon{edition:\"2026\"}\n\n# KinoChest's catalogue of one library:"),
        "{text}"
    );
    let path = Value::String(folder.to_str().unwrap().to_owned());
    assert!(text.contains(&format!(
        "\nkinochest/library{{\n  schema:        1\n  path:          {}\n  root_identity: \"drive\"\n\n  movie{{\n    file:",
        serde_axon::writer::to_string(&path).unwrap()
    )));
    assert!(text.ends_with("\n  }\n}\n"));
    // Core AXON Next, with its default limits, reads it as a library node holding a node for
    // each video, in the order of their paths.
    let Value::Node(node) = serde_axon::from_str_value(&text).unwrap() else {
        panic!("expected a node");
    };
    assert_eq!(node.name, "kinochest/library");
    let kinds: Vec<&str> = node
        .children
        .iter()
        .map(|child| match child {
            Value::Node(video) => video.name.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(kinds, ["movie", "episode"]);
    // Times are date-times in UTC; the file's to its nanosecond.
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    assert!(
        lines.contains(&"added:            ^2025-12-11T05:50:22Z"),
        "{text}"
    );
    assert!(
        lines.contains(&"modified:   ^2025-12-11T05:48:21.1234567Z"),
        "{text}"
    );
    assert!(lines.contains(&"manual_match:     true"), "{text}");
    assert!(lines.contains(&"shelf_genre:      \"Comédie\""), "{text}");
    assert!(lines.contains(&"details{") && lines.contains(&"fingerprint{"));
}

#[test]
fn every_field_round_trips_through_the_document() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let details = |n: u32| ExtendedDetails {
        imdb_rating: format!("{n}.5"),
        runtime: format!("{n}0 min"),
        genre: "Drama, Comedy".into(),
        director: "Ana \"Nan\" Ruiz".into(),
        plot: "Line one\nline two\ttabbed \\ back\u{7} and 😀 é".into(),
        poster_url: format!("https://example.invalid/{n}.jpg"),
        rotten_tomatoes: "93%".into(),
        metacritic: "81/100".into(),
    };
    let movie_key = "Films/Movie (2024).mkv";
    let episode_key = "Shows/Show/Show.E07.mkv";
    let orphan_key = "Shows/Unknown.mkv";
    let path = |key: &str| library_path(&folder, key).to_str().unwrap().to_owned();
    let movie = AxonCatalogRecord::Movie {
        title: "Movie: The \"Sequel\"".into(),
        year: "2024".into(),
        imdb_id: "tt0000001".into(),
        imdb_url: "https://www.imdb.com/title/tt0000001/".into(),
        raw_filename: "Movie (2024).mkv".into(),
        file_path: path(movie_key),
        watched: true,
        fingerprint: FileFingerprint {
            size_bytes: u64::MAX,
            modified_unix_secs: 1_700_000_000,
            modified_subsec_nanos: 5,
            object: Some([u64::MAX, 7]),
        },
        details: details(7),
        manual_match: true,
        last_lookup_unix_secs: 1_700_000_001,
        shelf_genre: "Comedy".into(),
        tmdb_id: "603".into(),
        omdb_pending: true,
        imdb_rated_unix_secs: 1_700_000_002,
        collection: "The Collection".into(),
        collection_tmdb_id: "2344".into(),
        collection_checked_unix_secs: 1_700_000_003,
        scores_checked_unix_secs: 1_700_000_004,
        added_unix_secs: 253_402_300_799,
    };
    let episode = AxonCatalogRecord::TvSeriesEpisode {
        show_name: "Show".into(),
        year_display: "2019–2024".into(),
        series_imdb_id: "tt0000002".into(),
        series_imdb_url: "https://www.imdb.com/title/tt0000002/".into(),
        episode_name: "Seven".into(),
        season_number: None,
        episode_number: 7,
        episode_imdb_id: "tt0000003".into(),
        episode_imdb_url: "https://www.imdb.com/title/tt0000003/".into(),
        raw_filename: "Show.E07.mkv".into(),
        file_path: path(episode_key),
        watched: false,
        fingerprint: FileFingerprint {
            size_bytes: 0,
            // Past the last second an AXON date-time can show.
            modified_unix_secs: 300_000_000_000,
            modified_subsec_nanos: 999_999_999,
            object: None,
        },
        details: details(8),
        manual_match: true,
        last_lookup_unix_secs: 1,
        shelf_genre: "Mystery".into(),
        series_tvdb_id: "81189".into(),
        episode_tvdb_id: "349232".into(),
        omdb_pending: true,
        series_tmdb_id: "1396".into(),
        episode_tmdb_id: "62085".into(),
        series_plot: "A show.\nIn two lines.".into(),
        series_imdb_rating: "9.5".into(),
        imdb_rated_unix_secs: 1_700_000_005,
        imdb_listed_unix_secs: 1_700_000_006,
        added_unix_secs: 300_000_000_001,
    };
    let mut orphan = record(&folder, orphan_key);
    orphan.set_fingerprint(FileFingerprint::default());
    let catalog = AxonDirectoryCatalog {
        library_root: folder.to_str().unwrap().to_owned(),
        root_identity: "volume \"7\"\\".into(),
        entries: BTreeMap::from([
            (movie_key.into(), movie),
            (episode_key.into(), episode),
            (orphan_key.into(), orphan),
        ]),
        ..Default::default()
    };
    let catalogue = files.open();
    assert_eq!(catalogue.save(&CatalogUpdate::full(catalog.clone())), Ok(3));
    let loaded = files.open().load(&folder).unwrap().catalog;
    assert_eq!(loaded.entries, catalog.entries);
    assert_eq!(loaded.root_identity, catalog.root_identity);
    let text = files.text(&folder);
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    for line in [
        "modified:              300000000000",
        "modified_subsec_nanos: 999999999",
        "modified:   ^2023-11-14T22:13:20.000000005Z",
        "object:     (18446744073709551615 7)",
        "modified:   null",
        "added:              ^9999-12-31T23:59:59Z",
        "added:              300000000001",
    ] {
        assert!(lines.contains(&line), "{line} in {text}");
    }
}

#[test]
fn hand_edits_in_any_axon_layout_read_the_same() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let text = files.text(&folder);
    let without_comments: String = text
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let one_line = without_comments
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let commented = text
        .replace(
            "\n  movie{",
            "\n  # A film.\n  movie{\n    # Its title follows.",
        )
        .replace("\n    details{", "\n    # What it is.\n    details{");
    let offsets = edit_video(&text, EPISODE, |node| {
        set_field(node, "added", "^2025-12-11T06:50:22+01:00")
    });
    let seconds = edit_video(&text, EPISODE, |node| {
        set_field(node, "added", "1765432222")
    });
    let split_time = edit_video(&text, MOVIE, |node| {
        set_field(
            node,
            "modified",
            "1765432101\n      modified_subsec_nanos: 123456700",
        )
    });
    for (n, variant) in [
        format!("\u{feff}{}", text.replace('\n', "\r\n")),
        without_comments,
        one_line,
        commented,
        offsets,
        seconds,
        split_time,
    ]
    .into_iter()
    .enumerate()
    {
        assert_ne!(variant, text);
        files.write(&folder, &variant);
        assert_eq!(
            catalogue.load(&folder).unwrap().catalog.entries,
            original.entries,
            "variant {n}"
        );
    }
    // A date alone stands for its first second, in UTC.
    let date = edit_video(&text, EPISODE, |node| {
        set_field(node, "added", "^2025-12-11")
    });
    files.write(&folder, &date);
    assert_eq!(
        catalogue.load(&folder).unwrap().catalog.entries[EPISODE].added_unix_secs(),
        1_765_411_200
    );
}

#[test]
fn a_document_changed_by_hand_is_read_at_the_next_open_and_kept_by_edits() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let edited = edit_video(&files.text(&folder), MOVIE, |node| {
        set_field(node, "title", "\"Éclat, Restored\"")
    });
    files.write(&folder, &edited);
    let loaded = catalogue.load(&folder).unwrap().catalog;
    let AxonCatalogRecord::Movie { title, .. } = &loaded.entries[MOVIE] else {
        panic!("expected a movie");
    };
    assert_eq!(title, "Éclat, Restored");
    // A watched mark on the other video keeps the title written by hand.
    assert_eq!(catalogue.save(&patch(&original, EPISODE)), Ok(1));
    let reloaded = files.open().load(&folder).unwrap().catalog;
    assert_eq!(reloaded.entries[MOVIE], loaded.entries[MOVIE]);
    assert!(reloaded.entries[EPISODE].is_watched());
}

#[test]
fn the_document_changes_only_where_the_catalogue_does() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let before = files.text(&folder);
    catalogue.save(&patch(&original, EPISODE)).unwrap();
    let after = files.text(&folder);
    let changed: Vec<(&str, &str)> = before
        .lines()
        .zip(after.lines())
        .filter(|(old, new)| old != new)
        .collect();
    assert_eq!(before.lines().count(), after.lines().count());
    assert_eq!(
        changed,
        [("    watched:          false", "    watched:          true")]
    );
}

#[test]
fn an_unreadable_or_foreign_document_is_never_replaced() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let other = files.folder("Shows");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    let document = catalogue.library_file(&folder).unwrap();
    let name = document.file_name().unwrap().to_str().unwrap().to_owned();
    for text in [
        "",
        "kinochest/library{\n  schema: 1\n",
        "kinochest/settings{ schema: 1 path: \"x\" root_identity: \"\" }",
        "[1 2 3]",
        "\u{feff}\u{feff}kinochest/library{}",
    ] {
        std::fs::write(&document, text).unwrap();
        let message = catalogue.load(&folder).unwrap_err();
        assert!(message.contains(&name), "{message}");
        assert!(
            catalogue
                .save(&CatalogUpdate::full(original.clone()))
                .is_err()
        );
        assert!(catalogue.save(&patch(&original, MOVIE)).is_err());
        assert_eq!(std::fs::read_to_string(&document).unwrap(), text);
    }
    std::fs::write(&document, b"\xff\xfe not text").unwrap();
    assert!(catalogue.load(&folder).unwrap_err().contains("UTF-8"));
    // A mistake in the AXON is found by its line.
    let broken = "axon{edition:\"2026\"}\n\nkinochest/library{\n  schema: 1\n  path: ]\n}\n";
    std::fs::write(&document, broken).unwrap();
    let message = catalogue.load(&folder).unwrap_err();
    assert!(message.contains("at line 5"), "{message}");
    assert!(
        catalogue
            .save(&CatalogUpdate::full(original.clone()))
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&document).unwrap(), broken);
    // Another library's document under this library's name is never read as this library's.
    catalogue
        .save(&CatalogUpdate::full(library(&other, "other")))
        .unwrap();
    let foreign = std::fs::read(catalogue.library_file(&other).unwrap()).unwrap();
    std::fs::write(&document, &foreign).unwrap();
    assert!(
        catalogue
            .load(&folder)
            .unwrap_err()
            .contains("another folder")
    );
    assert!(catalogue.save(&CatalogUpdate::full(original)).is_err());
    assert_eq!(std::fs::read(&document).unwrap(), foreign);
}

#[test]
fn a_document_moved_out_while_its_library_is_open_is_written_again_whole() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let document = catalogue.library_file(&folder).unwrap();
    // Broken by hand while the library is open: a save says how to go on from there, and
    // opening the library says how to go on from a library that is not open.
    std::fs::write(&document, "kinochest/library{").unwrap();
    let message = catalogue.save(&patch(&original, MOVIE)).unwrap_err();
    assert!(
        message.starts_with(&format!(
            "The catalogue file {} cannot be used. It is not valid AXON Next",
            document.display()
        )),
        "{message}"
    );
    assert!(
        message.ends_with(
            "Correct the file, or move it out of the catalogue folder for KinoChest to write it \
             again from the open library."
        ),
        "{message}"
    );
    let message = catalogue.load(&folder).unwrap_err();
    assert!(
        message.ends_with(
            "Correct the file, or move it out of the catalogue folder to catalogue the library \
             afresh."
        ),
        "{message}"
    );
    // Moved out: a save of some of its videos has no document to change, and says so.
    let moved = files.0.join("moved.axn2");
    std::fs::rename(&document, &moved).unwrap();
    let update = patch(&original, MOVIE);
    assert_eq!(catalogue.save(&update).unwrap_err(), catalogue::NO_DOCUMENT);
    assert!(!document.exists());
    // The window then saves the open library whole, which writes the document again.
    let mut open = original.clone();
    open.entries
        .insert(MOVIE.to_owned(), update.entries[MOVIE].clone());
    assert_eq!(
        catalogue.save(&CatalogUpdate::full(open.clone())).unwrap(),
        2
    );
    let reopened = catalogue.load(&folder).unwrap();
    assert!(reopened.on_disk);
    assert_eq!(reopened.catalog.entries, open.entries);
    assert!(reopened.catalog.entries[MOVIE].is_watched());
    assert_eq!(
        std::fs::read_to_string(moved).unwrap(),
        "kinochest/library{"
    );
}

#[test]
fn a_long_windows_path_is_given_in_the_verbatim_form() {
    let units = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
    for (full, expected) in [
        (
            r"C:\Media Tools\KinoChest\data\catalogue\Videos-0123456789abcdef.axn2",
            r"\\?\C:\Media Tools\KinoChest\data\catalogue\Videos-0123456789abcdef.axn2",
        ),
        (
            r"\\nas\share\KinoChest\data\catalogue\Films-0123456789abcdef.axn2",
            r"\\?\UNC\nas\share\KinoChest\data\catalogue\Films-0123456789abcdef.axn2",
        ),
        (
            r"\\?\C:\already\verbatim.axn2",
            r"\\?\C:\already\verbatim.axn2",
        ),
        (r"\\?\UNC\nas\share\x.axn2", r"\\?\UNC\nas\share\x.axn2"),
        (r"\\.\device\x", r"\\.\device\x"),
    ] {
        assert_eq!(catalogue::verbatim(&units(full)), units(expected), "{full}");
    }
}

#[test]
fn a_newer_schema_is_left_alone() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let newer = files
        .text(&folder)
        .replace("schema:        1", "schema:        2");
    files.write(&folder, &newer);
    assert!(
        catalogue
            .load(&folder)
            .unwrap_err()
            .contains("newer version of KinoChest")
    );
    assert!(
        catalogue
            .save(&CatalogUpdate::full(original.clone()))
            .is_err()
    );
    assert!(catalogue.save(&patch(&original, MOVIE)).is_err());
    assert_eq!(files.text(&folder), newer);
}

#[test]
fn video_paths_cannot_require_the_video_itself_to_be_a_directory() {
    for suffix in ["/", "/."] {
        let files = Fixture::new();
        let folder = files.folder("Films");
        let original = library(&folder, "drive");
        let full = CatalogUpdate::full(original.clone());
        files.open().save(&full).unwrap();
        let mut invalid = original.clone();
        let record = invalid.entries.get_mut(MOVIE).unwrap();
        let wrong = format!("{}{suffix}", record.file_path());
        record.set_file_path(wrong.clone());
        let update = CatalogUpdate::full(invalid);
        let mut pending = original.clone();
        assert!(update.overlay(&mut pending).is_err());
        assert_eq!(pending, original);
        assert!(files.open().save(&update).is_err());

        // A record already in the document gets the same check before it is loaded or a full
        // scan may write over it.
        let spelt = serde_axon::writer::to_string(&Value::String(wrong)).unwrap();
        let edited = edit_video(&files.text(&folder), MOVIE, |node| {
            set_field(node, "file_path", &spelt)
        });
        files.write(&folder, &edited);
        let catalogue = files.open();
        assert!(catalogue.load(&folder).unwrap_err().contains(MOVIE));
        assert!(catalogue.save(&full).is_err());
        assert_eq!(files.text(&folder), edited);
    }
}

#[test]
fn a_damaged_watched_field_cannot_silently_clear_viewing_history() {
    let files = Fixture::new();
    let folder = files.folder("Library");
    let mut original = library(&folder, "drive");
    original.entries.get_mut(MOVIE).unwrap().set_watched(true);
    files
        .open()
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let text = files.text(&folder);
    let watched = |value: &'static str| {
        edit_video(&text, MOVIE, move |node| set_field(node, "watched", value))
    };
    for invalid in [
        edit_video(&text, MOVIE, |node| node.replace("watched:", "watchex:")),
        edit_video(&text, MOVIE, |node| {
            node.lines()
                .filter(|line| !line.trim_start().starts_with("watched:"))
                .collect::<Vec<_>>()
                .join("\n")
        }),
        watched("\"true\""),
        watched("1"),
        watched("null"),
        watched("yes"),
        edit_video(&text, MOVIE, |node| {
            node.replace("fingerprint{", "fingerprint{\n      unknown: 1")
        }),
        edit_video(&text, MOVIE, |node| {
            node.replace("details{", "details{\n      unknown: \"1\"")
        }),
    ] {
        assert_ne!(invalid, text);
        files.write(&folder, &invalid);
        let catalogue = files.open();
        // No poster can be known unwanted while a document cannot be read.
        assert!(catalogue.poster_urls().is_none());
        let check_message = |message: &str| {
            assert!(message.contains(MOVIE), "{message}");
            assert!(
                !message.contains("watchex") && !message.contains("expected one of"),
                "{message}"
            );
        };
        check_message(&catalogue.load(&folder).unwrap_err());
        check_message(&catalogue.save(&patch(&original, MOVIE)).unwrap_err());
        assert!(
            catalogue
                .save(&CatalogUpdate::full(original.clone()))
                .is_err()
        );
        let mut shorter = original.clone();
        shorter.entries.remove(MOVIE);
        assert!(catalogue.save(&CatalogUpdate::full(shorter)).is_err());
        assert_eq!(files.text(&folder), invalid);
    }
}

#[test]
fn a_misfiled_record_cannot_be_loaded_overwritten_or_removed_by_a_scan() {
    let files = Fixture::new();
    let folder = files.folder("Library");
    let original = library(&folder, "drive");
    files
        .open()
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    let moved = library_path(&folder, MOVIE).display().to_string();
    let spelt = serde_axon::writer::to_string(&Value::String(moved)).unwrap();
    let invalid = edit_video(&files.text(&folder), EPISODE, |node| {
        set_field(node, "file_path", &spelt)
    });
    files.write(&folder, &invalid);
    let catalogue = files.open();
    assert!(
        Catalogue::check_folder(catalogue.path())
            .unwrap_err()
            .contains(EPISODE)
    );
    assert!(catalogue.load(&folder).unwrap_err().contains(EPISODE));
    assert!(
        catalogue
            .save(&CatalogUpdate::full(original.clone()))
            .is_err()
    );
    let mut shorter = original.clone();
    shorter.entries.remove(EPISODE);
    shorter.entries.get_mut(MOVIE).unwrap().set_watched(true);
    assert!(catalogue.save(&CatalogUpdate::full(shorter)).is_err());
    assert!(catalogue.save(&patch(&original, MOVIE)).is_err());
    assert_eq!(files.text(&folder), invalid);
}

#[test]
fn a_video_edit_cannot_silently_convert_mistyped_axon_fields() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    let full = CatalogUpdate::full(original.clone());
    files.open().save(&full).unwrap();
    let text = files.text(&folder);
    let on = |key: &str, name: &'static str, value: &'static str| {
        edit_video(&text, key, move |node| set_field(node, name, value))
    };
    for (key, damaged) in [
        (MOVIE, on(MOVIE, "imdb_id", "^2026-01-01")),
        (MOVIE, on(MOVIE, "year", "2025")),
        (MOVIE, on(MOVIE, "title", "Eclat{}")),
        (MOVIE, on(MOVIE, "plot", "1.25d")),
        (MOVIE, on(MOVIE, "size_bytes", "\"4294967297\"")),
        (MOVIE, on(MOVIE, "modified", "\"2025-12-11\"")),
        (
            MOVIE,
            edit_video(&text, MOVIE, |node| {
                node.replace("size_bytes:", "object: (1 2 3)\n      size_bytes:")
            }),
        ),
        (EPISODE, on(EPISODE, "added", "\"yesterday\"")),
        (EPISODE, on(EPISODE, "episode_number", "3.0")),
        (EPISODE, on(EPISODE, "season_number", "\"2\"")),
        (
            MOVIE,
            edit_video(&text, MOVIE, |node| node.replace("details{", "details: {")),
        ),
        (
            MOVIE,
            edit_video(&text, MOVIE, |node| {
                node.replace("fingerprint{", "fingerprint{\n      fingerprint{}")
            }),
        ),
        (
            EPISODE,
            edit_video(&text, EPISODE, |node| {
                node.replace("    details{", "    details{}\n    details{")
            }),
        ),
    ] {
        assert_ne!(damaged, text);
        files.write(&folder, &damaged);
        let catalogue = files.open();
        assert!(catalogue.load(&folder).unwrap_err().contains(key));
        assert!(catalogue.save(&patch(&original, MOVIE)).is_err());
        assert!(catalogue.save(&full).is_err());
        assert_eq!(files.text(&folder), damaged);
    }
}

#[test]
fn stale_temporary_files_go_at_open_and_saves_leave_none_behind() {
    let files = Fixture::new();
    let path = files.0.join(CATALOGUE_FOLDER);
    std::fs::create_dir(&path).unwrap();
    let stale = path.join(".kinochest-4294967295-7.tmp");
    let ours = path.join(format!(".kinochest-{}-7.tmp", std::process::id()));
    let kept = [
        path.join(".kinochest-4294967295-07.tmp"),
        path.join(".kinochest-x-7.tmp"),
        path.join(".kinochest-4294967295-7.tmp.bak"),
        path.join("notes.txt"),
    ];
    for file in kept.iter().chain([&stale, &ours]) {
        std::fs::write(file, "temporary").unwrap();
    }
    let directory = path.join(".kinochest-4294967294-8.tmp");
    std::fs::create_dir(&directory).unwrap();
    let catalogue = files.open();
    assert!(!stale.exists());
    assert!(ours.exists() && directory.is_dir());
    assert!(kept.iter().all(|file| file.exists()));
    let folder = files.folder("Films");
    let original = library(&folder, "drive");
    catalogue
        .save(&CatalogUpdate::full(original.clone()))
        .unwrap();
    catalogue.save(&patch(&original, MOVIE)).unwrap();
    let names: BTreeSet<PathBuf> = std::fs::read_dir(&path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let mut expected: BTreeSet<PathBuf> = kept.into_iter().collect();
    expected.extend([ours, directory, catalogue.library_file(&folder).unwrap()]);
    assert_eq!(names, expected);
}

#[test]
fn a_copied_catalogue_is_checked_document_by_document() {
    let files = Fixture::new();
    let first = files.folder("Films");
    let second = files.folder("Shows");
    let catalogue = files.open();
    catalogue
        .save(&CatalogUpdate::full(library(&first, "a")))
        .unwrap();
    catalogue
        .save(&CatalogUpdate::full(library(&second, "b")))
        .unwrap();
    std::fs::write(
        catalogue.path().join(".kinochest-4294967295-1.tmp"),
        "skipped",
    )
    .unwrap();
    std::fs::create_dir(catalogue.path().join("notes.axn2")).unwrap();
    assert_eq!(Catalogue::check_folder(catalogue.path()), Ok(2));
    let damaged = catalogue.library_file(&second).unwrap();
    std::fs::write(&damaged, "kinochest/library{").unwrap();
    let message = Catalogue::check_folder(catalogue.path()).unwrap_err();
    assert!(
        message.contains(damaged.file_name().unwrap().to_str().unwrap()),
        "{message}"
    );
    assert!(Catalogue::check_folder(&files.0.join("missing")).is_err());
}

pub(crate) fn numbered_catalogue(folder: &Path, count: usize) -> AxonDirectoryCatalog {
    let sample = record(folder, "Film.mkv");
    let mut catalog = AxonDirectoryCatalog {
        library_root: folder.to_str().unwrap().to_owned(),
        root_identity: "drive".to_owned(),
        ..Default::default()
    };
    for n in 0..count {
        let key = format!("Film {n:05}.mkv");
        let mut row = sample.clone();
        row.set_file_path(folder.join(&key).display().to_string());
        row.set_raw_filename(key.clone());
        catalog.entries.insert(key, row);
    }
    catalog
}

#[test]
fn a_full_rescan_checks_even_disappearing_rows_before_replacing_a_large_document() {
    let files = Fixture::new();
    let folder = files.folder("Films");
    let db = files.open();
    let count = catalogue::RECORD_BATCH + 1;
    let mut update = CatalogUpdate::full(numbered_catalogue(&folder, count));
    assert_eq!(db.save(&update), Ok(count));
    let first = files.text(&folder);
    assert_eq!(db.save(&update), Ok(0));
    assert_eq!(files.text(&folder), first);
    update.root_identity = "replacement".into();
    assert_eq!(db.save(&update), Ok(0));
    assert_eq!(
        db.load(&folder).unwrap().catalog.root_identity,
        "replacement"
    );

    let (last, _) = Arc::make_mut(&mut update.entries).pop_last().unwrap();
    let intact = files.text(&folder);
    let invalid = edit_video(&intact, &last, |node| {
        set_field(node, "file_path", "\"Other.mkv\"")
    });
    files.write(&folder, &invalid);
    let error = db.save(&update).unwrap_err();
    assert!(error.contains(&last), "{error}");
    assert_eq!(files.text(&folder), invalid);
    files.write(&folder, &intact);
    assert_eq!(db.save(&update), Ok(1));
    assert_eq!(db.save(&update), Ok(0));
}

#[test]
fn ordered_change_counts_include_interleaved_and_trailing_removals() {
    use crate::Core::catalogue::changed_entries;
    let base = numbered_catalogue(Path::new("Films"), parallel::ROW_BATCH * 2 + 13);
    let mut previous = BTreeMap::new();
    let mut next = BTreeMap::new();
    let mut affected = 0;
    for (n, (key, mut row)) in base.entries.into_iter().enumerate() {
        if n % 5 != 1 {
            previous.insert(key.clone(), row.clone());
        }
        if n % 5 == 2 {
            row.set_watched(true);
        }
        if n % 5 != 0 {
            next.insert(key, row);
        }
        affected += usize::from(n % 5 < 3);
    }
    assert_eq!(changed_entries(&previous, next.iter()), affected);
    assert_eq!(changed_entries(&next, previous.iter()), affected);
    assert_eq!(changed_entries(&next, next.iter()), 0);
    assert_eq!(
        changed_entries(&previous, BTreeMap::new().iter()),
        previous.len()
    );
    assert_eq!(changed_entries(&BTreeMap::new(), next.iter()), next.len());
}

#[test]
fn failed_update_validation_preserves_the_first_error_and_the_loaded_rows() {
    let folder = Path::new("Films");
    let mut catalog = numbered_catalogue(folder, parallel::ROW_BATCH + 2);
    let mut original = library(folder, "drive");
    let before = original.clone();
    let mut values = catalog.entries.values_mut().skip(parallel::ROW_BATCH - 1);
    let first = values.next().unwrap();
    let mut invalid = *first.fingerprint();
    invalid.modified_subsec_nanos = 1_000_000_000;
    first.set_fingerprint(invalid);
    values.next().unwrap().set_raw_filename("Wrong.mkv".into());
    let update = CatalogUpdate::full(catalog);
    assert_eq!(
        update.overlay(&mut original),
        Err("Invalid file modification time in catalogue".into())
    );
    assert_eq!(original, before);
}

#[test]
fn save_verification_checks_every_row_across_batch_edges_and_both_identifiers() {
    use crate::Core::catalogue::{RECORD_BATCH, library_text, verify_save};
    let mut entries = numbered_catalogue(Path::new("Films"), RECORD_BATCH + 1).entries;
    let text = library_text("Films", "drive", entries.iter(), &[]).unwrap();
    verify_save(&text, "Films", "drive", entries.iter()).unwrap();
    assert!(verify_save(&text, "Films", "other", entries.iter()).is_err());
    assert!(verify_save(&text, "Other", "drive", entries.iter()).is_err());
    let last = format!("Film {RECORD_BATCH:05}.mkv");
    let duplicate = text.replacen(&last, "Film 00000.mkv", 1);
    assert!(verify_save(&duplicate, "Films", "drive", entries.iter()).is_err());
    entries.get_mut(&last).unwrap().set_watched(true);
    assert!(verify_save(&text, "Films", "drive", entries.iter()).is_err());
    entries.remove(&last);
    assert!(verify_save(&text, "Films", "drive", entries.iter()).is_err());
}

#[test]
fn disk_comparison_handles_short_reads_and_rejects_truncation_suffixes_and_corruption() {
    use crate::Core::catalogue::verify_bytes;
    use std::io::{self, Read};
    struct Fragments<'a>(&'a [u8]);
    impl Read for Fragments<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            assert!(bytes.len() <= 65536);
            let len = bytes.len().min(317);
            self.0.read(&mut bytes[..len])
        }
    }
    let mut data: Vec<u8> = (0..(65536 * 2 + 7)).map(|n| (n % 251) as u8).collect();
    verify_bytes(Fragments(&data), &data).unwrap();
    verify_bytes(Fragments(&[]), &[]).unwrap();
    let short = &data[..data.len() - 1];
    assert!(verify_bytes(Fragments(short), &data).is_err());
    assert!(verify_bytes(Fragments(&data), short).is_err());
    let expected = data.clone();
    for index in [0, 65535, 65536, 131072, data.len() - 1] {
        data[index] ^= 1;
        assert!(verify_bytes(Fragments(&data), &expected).is_err());
        data[index] ^= 1;
    }
}

#[test]
fn an_edit_during_a_full_save_shares_the_scan_and_keeps_all_three_kinds_of_rows() {
    use crate::Core::catalogue::records::SaveRecords;
    let files = Fixture::new();
    let root = files.folder("Movies");
    let mut catalog = numbered_catalogue(&root, 259);
    let hidden = BTreeMap::from([catalog.entries.pop_first().unwrap()]);
    let missing = BTreeMap::from([catalog.entries.pop_last().unwrap()]);
    let hidden_key = hidden.first_key_value().unwrap().0.clone();
    let missing_key = missing.first_key_value().unwrap().0.clone();
    let first = SaveRecords {
        catalog: &catalog,
        hidden: &hidden,
        missing: &missing,
    };
    let pending = CatalogUpdate::full(first.snapshot());
    let db = files.open();
    assert_eq!(db.save(&pending).unwrap(), 259);
    let key = "Film 00256.mkv";
    catalog.entries.get_mut(key).unwrap().set_watched(true);
    let view = SaveRecords {
        catalog: &catalog,
        hidden: &hidden,
        missing: &missing,
    };
    let watched = view.edited(Some(&pending), [key].into_iter()).unwrap();
    assert!(Arc::ptr_eq(&watched.entries, &pending.entries));
    assert_eq!(watched.amendments.as_ref().unwrap().len(), 1);
    assert!(!pending.entries[key].is_watched());
    let mut hidden = hidden;
    let mut missing = missing;
    hidden
        .get_mut(&hidden_key)
        .unwrap()
        .set_poster_url("https://example.invalid/new.jpg".into());
    missing
        .get_mut(&missing_key)
        .unwrap()
        .set_shelf_genre("Thriller".into());
    let view = SaveRecords {
        catalog: &catalog,
        hidden: &hidden,
        missing: &missing,
    };
    let all = view
        .edited(
            Some(&watched),
            [hidden_key.as_str(), missing_key.as_str()].into_iter(),
        )
        .unwrap();
    assert!(all.complete);
    assert!(Arc::ptr_eq(&pending.entries, &all.entries));
    assert!(!watched.same_snapshot(&all));
    assert_eq!(watched.amendments.as_ref().unwrap().len(), 1);
    assert_eq!(all.amendments.as_ref().unwrap().len(), 3);
    let expected = view.snapshot();
    assert!(all.rows().eq(expected.entries.iter()));
    let mut reopened = db.load(&root).unwrap().catalog;
    all.overlay(&mut reopened).unwrap();
    assert_eq!(reopened.entries, expected.entries);
    assert_eq!(db.save(&all).unwrap(), 3);
    assert_eq!(db.save(&all).unwrap(), 0);
    assert_eq!(
        files.open().load(&root).unwrap().catalog.entries,
        expected.entries
    );
    assert_eq!(db.save(&watched).unwrap(), 2);
    assert_eq!(db.save(&all).unwrap(), 2);
}

#[test]
fn an_unrelated_drive_replacement_or_unlisted_file_forces_a_fresh_snapshot() {
    let files = Fixture::new();
    let root = files.folder("Shows");
    let mut catalog = library(&root, "drive");
    let mut pending = CatalogUpdate::full(catalog.clone());
    let empty = BTreeMap::new();
    let edit = |library: &AxonDirectoryCatalog, key: &str| {
        catalogue::records::SaveRecords {
            catalog: library,
            hidden: &empty,
            missing: &empty,
        }
        .edited(Some(&pending), [key].into_iter())
    };
    assert!(edit(&catalog, "new.mkv").is_none());
    catalog.root_identity = "another".into();
    assert!(edit(&catalog, MOVIE).is_none());
    catalog.root_identity = "drive".into();
    let row = catalog.entries.get_mut(MOVIE).unwrap();
    let mut stamp = *row.fingerprint();
    stamp.object = Some([7, 9]);
    row.set_fingerprint(stamp);
    assert!(edit(&catalog, MOVIE).is_none());
    catalog.entries.remove(MOVIE);
    assert!(edit(&catalog, EPISODE).is_none());

    let db = files.open();
    db.save(&pending).unwrap();
    let original = files.text(&root);
    let mut changed = pending.entries[EPISODE].clone();
    changed.set_watched(true);
    let mut edits = BTreeMap::from([
        ("A.mkv".into(), record(&root, "A.mkv")),
        (EPISODE.into(), changed),
    ]);
    pending.amendments = Some(Arc::new(edits.clone()));
    assert!(db.save(&pending).is_err());
    assert!(pending.rows().last().unwrap().1.is_watched());
    edits.remove("A.mkv");
    edits.get_mut(EPISODE).unwrap().set_fingerprint(stamp);
    pending.amendments = Some(Arc::new(edits));
    assert!(db.save(&pending).is_err());
    assert_eq!(files.text(&root), original);
}

#[test]
fn overlapping_multi_window_edits_are_cumulative_and_do_not_change_earlier_jobs() {
    crate::Core::resources::worker_limit();
    let mut catalog = numbered_catalogue(Path::new("Films"), parallel::ROW_BATCH + 73);
    let empty = BTreeMap::new();
    let full = CatalogUpdate::full(catalog.clone());
    for row in catalog.entries.values_mut() {
        row.set_watched(true);
    }
    let view = catalogue::records::SaveRecords {
        catalog: &catalog,
        hidden: &empty,
        missing: &empty,
    };
    let keys = catalog.entries.keys().map(String::as_str);
    let batch = view.edited(Some(&full), keys.clone()).unwrap();
    assert!(batch.rows().all(|(_, r)| r.is_watched()));
    assert!(full.rows().all(|(_, r)| !r.is_watched()));
    let partial = view.edited(None, keys.take(1)).unwrap();
    assert!(!partial.complete);
    assert!(partial.amendments.is_none());
    let first = "Film 00000.mkv";
    catalog.entries.get_mut(first).unwrap().set_watched(false);
    let view = catalogue::records::SaveRecords {
        catalog: &catalog,
        hidden: &empty,
        missing: &empty,
    };
    let keys = [first, "Film 00002.mkv", first];
    let next = view.edited(Some(&batch), keys.into_iter()).unwrap();
    assert!(next.rows().eq(catalog.entries.iter()));
    assert!(batch.rows().all(|(_, r)| r.is_watched()));
    let next = view.edited(Some(&partial), keys.into_iter()).unwrap();
    assert_eq!(next.entries.len(), 2);
    assert!(!next.entries[first].is_watched());
    assert!(partial.entries[first].is_watched());
}

#[test]
fn transfer_snapshot_compares_all_three_maps_and_rejects_a_disguised_missing_row() {
    use crate::Core::catalogue::records::SaveRecords;
    let count = parallel::ROW_BATCH + 9;
    let original = numbered_catalogue(Path::new("Films"), count);
    let mut live = original.clone();
    let mut hidden = BTreeMap::new();
    let mut missing = BTreeMap::new();
    for (i, key) in original.entries.keys().enumerate() {
        let target = match i % 3 {
            1 => &mut hidden,
            2 => &mut missing,
            _ => continue,
        };
        target.insert(key.clone(), live.entries.remove(key).unwrap());
    }
    macro_rules! view {
        () => {
            SaveRecords {
                catalog: &live,
                hidden: &hidden,
                missing: &missing,
            }
        };
    }
    assert!(view!().unchanged(&original));
    assert_eq!(view!().snapshot(), original);
    let (key, row) = missing.pop_last().unwrap();
    live.entries.insert(key.clone(), row);
    assert!(view!().unchanged(&original));
    live.entries.get_mut(&key).unwrap().set_watched(true);
    assert!(!view!().unchanged(&original));
    live.entries.get_mut(&key).unwrap().set_watched(false);
    let old_root = std::mem::take(&mut live.root_identity);
    assert!(!view!().unchanged(&original));
    live.root_identity = old_root;
    assert!(view!().unchanged(&original));
    let duplicate = hidden.first_key_value().unwrap();
    missing.insert(duplicate.0.clone(), duplicate.1.clone());
    live.entries.remove(&key);
    assert!(!view!().unchanged(&original));
}

#[test]
fn partial_overlay_preserves_untouched_rows_and_counts_only_real_changes() {
    let files = Fixture::new();
    let folder = files.folder("Movies");
    let db = files.open();
    let mut live = numbered_catalogue(&folder, 525);
    let first = "Film 00000.mkv";
    let last = "Film 00524.mkv";
    let old_poster = "https://example.invalid/old.jpg";
    let new_poster = "https://example.invalid/new.jpg";
    live.entries
        .get_mut(first)
        .unwrap()
        .set_poster_url(old_poster.into());
    db.save(&CatalogUpdate::full(live.clone())).unwrap();
    let mut update = patch(&live, first);
    let mut entries = live.entries.clone();
    entries.remove("Film 00002.mkv");
    entries
        .get_mut(first)
        .unwrap()
        .set_poster_url(new_poster.into());
    entries.get_mut(last).unwrap().set_watched(true);
    let before = files.text(&folder);
    let mut stamp = *entries[last].fingerprint();
    stamp.modified_unix_secs += 1;
    entries.get_mut(last).unwrap().set_fingerprint(stamp);
    update.entries = Arc::new(entries);
    assert!(db.save(&update).is_err());
    assert_eq!(files.text(&folder), before);
    Arc::make_mut(&mut update.entries)
        .get_mut(last)
        .unwrap()
        .set_fingerprint(*live.entries[last].fingerprint());
    assert_eq!(db.save(&update), Ok(2));
    assert_eq!(db.save(&update), Ok(0));
    let candidates = [
        (PosterKind::Movie, old_poster.to_owned()),
        (PosterKind::Movie, new_poster.to_owned()),
    ];
    assert_eq!(
        db.referenced_posters(&candidates),
        Some(BTreeSet::from([candidates[1].clone()]))
    );
    let actual = db.load(&folder).unwrap().catalog;
    update.overlay(&mut live).unwrap();
    assert_eq!(actual, live);
    assert!(actual.entries[last].is_watched());
    assert_eq!(actual.entries[first].poster_url(), new_poster);
    assert!(actual.entries.contains_key("Film 00002.mkv"));
}
