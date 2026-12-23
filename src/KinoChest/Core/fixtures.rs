//! Records shared by the tests: two movies and a show with two episodes.
use super::{
    models::{AxonCatalogRecord, AxonDirectoryCatalog, ExtendedDetails, FileFingerprint},
    shelf::{self, Scope},
};

pub(crate) fn movie_genre(genre: &str) -> Scope {
    Scope::MovieGenre {
        genre: genre.into(),
        filter: shelf::BrowseFilter::Any,
    }
}

pub(crate) fn tv_genre(genre: &str) -> Scope {
    Scope::TvGenre {
        genre: genre.into(),
        filter: shelf::BrowseFilter::Any,
    }
}

pub(crate) fn movie(title: &str, year: &str, rating: &str, watched: bool) -> AxonCatalogRecord {
    AxonCatalogRecord::Movie {
        title: title.into(),
        year: year.into(),
        imdb_id: "tt0000001".into(),
        imdb_url: "https://www.imdb.com/title/tt0000001/".into(),
        raw_filename: format!("{title}.mkv"),
        file_path: format!("/lib/{title}.mkv"),
        watched,
        fingerprint: FileFingerprint {
            size_bytes: 1024,
            modified_unix_secs: 1,
            modified_subsec_nanos: 0,
            object: None,
        },
        details: ExtendedDetails {
            imdb_rating: rating.into(),
            genre: "Drama".into(),
            ..ExtendedDetails::default()
        },
        manual_match: false,
        last_lookup_unix_secs: 0,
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

pub(crate) fn episode(series_id: &str, years: &str, season: u32, ep: u32) -> AxonCatalogRecord {
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: "Show".into(),
        year_display: years.into(),
        series_imdb_id: series_id.into(),
        series_imdb_url: format!("https://www.imdb.com/title/{series_id}/"),
        episode_name: format!("Episode {ep}"),
        season_number: Some(season),
        episode_number: ep,
        episode_imdb_id: series_id.into(),
        episode_imdb_url: format!("https://www.imdb.com/title/{series_id}/"),
        raw_filename: format!("Show.S{season:02}E{ep:02}.mkv"),
        file_path: String::new(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails::default(),
        manual_match: false,
        last_lookup_unix_secs: 0,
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

pub(crate) fn catalog() -> AxonDirectoryCatalog {
    let mut catalog = AxonDirectoryCatalog::default();
    catalog
        .entries
        .insert("b.mkv".into(), movie("Beta", "2001", "7.0", true));
    catalog
        .entries
        .insert("a.mkv".into(), movie("Alpha", "1999", "8.5", false));
    catalog
        .entries
        .insert("s1e2.mkv".into(), episode("tt1000001", "2019 - 2023", 1, 2));
    catalog.entries.insert(
        "s1e1.mkv".into(),
        episode("tt1000001", "2019 - Present", 1, 1),
    );
    catalog
}

pub(crate) fn with_entry(key: &str, record: AxonCatalogRecord) -> AxonDirectoryCatalog {
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(key.into(), record);
    catalog
}
