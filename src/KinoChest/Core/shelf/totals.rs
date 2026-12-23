//! The figures shown for a library, counted in one plain pass. The tests compare the figures the app
//! keeps with these.
use super::browse_summary;
use crate::Core::{
    fixtures::{catalog, episode, movie},
    models::{AxonDirectoryCatalog, FileFingerprint, LibraryStats},
};

/// Compare the figures used on screen with a separate, sequential
/// reduction over the same catalogue in all tests that check totals.
pub(crate) fn compute_library_stats(catalog: &AxonDirectoryCatalog) -> LibraryStats {
    let mut expected = LibraryStats::default();
    let mut unique_shows = std::collections::BTreeSet::new();
    for record in catalog.entries.values() {
        expected.unmatched_count += usize::from(!record.has_match());
        if let Some(key) = catalog.series_links.key(record) {
            expected.episode_count += 1;
            expected.television_size.include(record.fingerprint());
            expected.missing_rating_count += usize::from(record.missing_episode_rating());
            unique_shows.insert(key);
        } else {
            expected.movie_count += 1;
            expected.movies_size.include(record.fingerprint());
        }
    }
    expected.series_count = unique_shows.len();
    let actual = browse_summary(catalog, 0).1;
    assert_eq!(actual, expected);
    actual
}

#[test]
fn mixed_library_totals_keep_unknown_sizes_and_unique_shows_across_batches() {
    crate::Core::resources::worker_limit();
    let mut library = AxonDirectoryCatalog::default();
    let count = crate::Core::parallel::ROW_BATCH + 5;
    let mut missing = 0;
    let mut unmatched = 0;
    for i in 0..count {
        let mut record = if i % 2 == 0 {
            movie("Example", "2025", "8.5", false)
        } else {
            episode("tt1234567", "2024", 1, i as u32)
        };
        if i != 1 {
            record.set_fingerprint(FileFingerprint {
                size_bytes: u64::MAX,
                ..Default::default()
            });
        }
        missing += usize::from(i % 2 != 0 && record.missing_episode_rating());
        unmatched += usize::from(!record.has_match());
        library.entries.insert(format!("{i:06}.mkv"), record);
    }
    library.reindex_series();
    let stats = compute_library_stats(&library);
    assert_eq!(stats.movie_count, count.div_ceil(2));
    assert_eq!(stats.episode_count, count / 2);
    assert_eq!(stats.series_count, 1);
    assert_eq!(
        (stats.missing_rating_count, stats.unmatched_count),
        (missing, unmatched)
    );
    assert!(!stats.movies_size.incomplete && stats.television_size.incomplete);
    assert_eq!(
        stats.total_size().bytes,
        (count - 1) as u128 * u128::from(u64::MAX)
    );
}

#[test]
fn sizes_follow_the_same_groups_as_the_three_media_counts() {
    let mut library = catalog();
    for (key, size) in [("s1e1.mkv", 4096), ("s1e2.mkv", 8192)] {
        library
            .entries
            .get_mut(key)
            .unwrap()
            .set_fingerprint(FileFingerprint {
                size_bytes: size,
                ..Default::default()
            });
    }
    let stats = compute_library_stats(&library);
    assert_eq!(
        (stats.movie_count, stats.series_count, stats.episode_count),
        (2, 1, 2)
    );
    assert_eq!(stats.movies_size.label(), "2 KB");
    assert_eq!(stats.television_size.label(), "12 KB");
    assert_eq!(stats.total_size().label(), "14 KB");
    for record in library.entries.values_mut() {
        record.set_watched(!record.is_watched());
    }
    assert_eq!(compute_library_stats(&library), stats);
}

#[test]
fn storage_distinguishes_missing_measurements_from_empty_files() {
    let mut library = AxonDirectoryCatalog::default();
    let empty = compute_library_stats(&library);
    assert_eq!(empty.movies_size.label(), "0 B");
    assert_eq!(empty.television_size.label(), "0 B");
    assert_eq!(empty.total_size().label(), "0 B");
    let mut row = movie("Alpha", "1999", "8.5", false);
    row.set_fingerprint(FileFingerprint::default());
    library.entries.insert("a.mkv".into(), row);
    assert_eq!(compute_library_stats(&library).movies_size.label(), "—");
    library
        .entries
        .get_mut("a.mkv")
        .unwrap()
        .set_fingerprint(FileFingerprint {
            modified_unix_secs: 1,
            ..Default::default()
        });
    assert_eq!(compute_library_stats(&library).movies_size.label(), "0 B");
    let partial = compute_library_stats(&catalog());
    assert_eq!(partial.movies_size.label(), "2 KB");
    assert_eq!(partial.television_size.label(), "—");
    assert_eq!(partial.total_size().label(), "≥ 2 KB");
}

#[test]
fn total_bytes_are_added_before_formatting_even_above_u64() {
    let mut library = catalog();
    for row in library.entries.values_mut() {
        row.set_fingerprint(FileFingerprint {
            size_bytes: u64::MAX,
            ..Default::default()
        });
    }
    let stats = compute_library_stats(&library);
    assert_eq!(stats.movies_size.bytes, u128::from(u64::MAX) * 2);
    assert_eq!(stats.television_size.bytes, stats.movies_size.bytes);
    assert_eq!(stats.total_size().bytes, u128::from(u64::MAX) * 4);
    assert_eq!(
        stats.total_size().label(),
        crate::Core::models::format_file_size(u128::from(u64::MAX) * 4)
    );
}

#[test]
fn movie_and_television_storage_are_independent_in_single_category_libraries() {
    let mut library = catalog();
    library
        .entries
        .retain(|_, row| row.episode_numbers().is_none());
    let movies = compute_library_stats(&library);
    assert_eq!(movies.movies_size.label(), "2 KB");
    assert_eq!(movies.television_size.label(), "0 B");
    assert_eq!(movies.total_size(), movies.movies_size);
    let mut library = catalog();
    library
        .entries
        .retain(|_, row| row.episode_numbers().is_some());
    for row in library.entries.values_mut() {
        row.set_fingerprint(FileFingerprint {
            size_bytes: 768,
            ..Default::default()
        });
    }
    let tv = compute_library_stats(&library);
    assert_eq!(tv.movies_size.label(), "0 B");
    assert_eq!(tv.television_size.bytes, 1536);
    assert_eq!(tv.total_size(), tv.television_size);
}
