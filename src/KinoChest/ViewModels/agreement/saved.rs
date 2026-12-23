//! Corrections and chosen genres are what the pages show, also after the catalogue is reopened.
use crate::Core::{
    catalogue::{
        CatalogUpdate,
        tests::{EPISODE, Fixture, MOVIE, library},
    },
    merge,
    models::AxonCatalogRecord,
    rematch::tests::{LOCAL_EPISODE, first_episode_correction},
};
use crate::ViewModels::{details::page::build_details_state, series::page::build_series_panel};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn a_first_episode_correction_preserves_the_live_genre_and_viewing_history() {
    let (mut catalog, mut fresh) = first_episode_correction();
    let shelves = merge::series_shelves(&catalog);
    merge::keep_live_choices(&mut fresh, &catalog.entries[LOCAL_EPISODE]);
    catalog.entries.insert(LOCAL_EPISODE.into(), fresh);
    merge::apply_series_shelves(&mut catalog, &shelves, &Default::default());
    let saved = &catalog.entries[LOCAL_EPISODE];
    assert_eq!(saved.episode_numbers(), Some((Some(1), 3)));
    assert_eq!(saved.title_imdb_id(), "tt1000003");
    assert!(saved.is_manual_match() && saved.is_watched());
    assert_eq!(saved.added_unix_secs(), 123);
    assert_eq!(saved.series_imdb_rating(), "8.7");
    assert!(saved.details().imdb_rating.is_empty());
    assert_eq!(saved.shelf_genre(), "Mystery");
    let info = build_details_state(&catalog, LOCAL_EPISODE, false, None).unwrap();
    assert_eq!(info.genre.as_str(), "Mystery");
}

#[test]
fn manual_info_genres_and_automatic_resets_survive_reopening_the_catalogue() {
    use crate::Core::shelf::{CoverTarget, choose_shelf};

    let files = Fixture::new();
    let folder = files.folder("Videos");
    let mut catalog = library(&folder, "drive-a");
    for record in catalog.entries.values_mut() {
        let details = match record {
            AxonCatalogRecord::Movie { details, .. }
            | AxonCatalogRecord::TvSeriesEpisode { details, .. } => details,
        };
        details.genre = "Adventure, Drama".into();
        record.set_shelf_genre(String::new());
    }
    files.open().save(&CatalogUpdate::full(catalog)).unwrap();
    for (movie, show) in [("Drama", "Mystery"), ("", "")] {
        {
            let catalogue = files.open();
            let mut current = catalogue.load(&folder).unwrap().catalog;
            for (key, value) in [(MOVIE, movie), (EPISODE, show)] {
                assert!(choose_shelf(&mut current, CoverTarget::Movie(key), value));
                catalogue
                    .save(&CatalogUpdate {
                        library_root: current.library_root.clone(),
                        root_identity: current.root_identity.clone(),
                        entries: Arc::new(BTreeMap::from([(
                            key.to_owned(),
                            current.entries[key].clone(),
                        )])),
                        amendments: None,
                        complete: false,
                    })
                    .unwrap();
            }
        }
        let reopened = files.open().load(&folder).unwrap().catalog;
        for (key, value) in [(MOVIE, movie), (EPISODE, show)] {
            let info = build_details_state(&reopened, key, false, None).unwrap();
            let expected = if value.is_empty() { "Adventure" } else { value };
            assert_eq!(info.genre.as_str(), expected);
            assert_eq!(reopened.entries[key].genres(), ["Adventure", "Drama"]);
        }
        let group = reopened
            .series_links
            .key(&reopened.entries[EPISODE])
            .unwrap();
        let panel = build_series_panel(&reopened, &group, "", |_| None).unwrap();
        assert_eq!(
            panel.state.genre.as_str(),
            if show.is_empty() { "Adventure" } else { show }
        );
    }
}
