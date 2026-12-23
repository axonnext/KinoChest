//! The shelf choosers on the info page and a show's page.
use super::{
    AppState, DetailsData, MainWindow, SeriesData, app, refresh, saving::queue_record_save,
    set_status,
};
use crate::Core::{
    models::{self, AxonCatalogRecord, AxonDirectoryCatalog},
    parallel,
    shelf::{self, CoverTarget, cover_target},
};
use slint::{ComponentHandle, SharedString};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

pub(super) fn register(ui: &MainWindow) {
    // A shelf chosen on the info page: for a movie, or for an episode's whole series.
    {
        let weak = ui.as_weak();
        ui.global::<DetailsData>()
            .on_shelf_chosen(move |record_key: SharedString, choice: i32| {
                let Some(ui) = weak.upgrade() else { return };
                let rc = app();
                let mut st = rc.borrow_mut();
                let Some(choices) = shelf::choices_for_record(&st.catalog, record_key.as_str())
                else {
                    return;
                };
                choose_shelf(
                    &ui,
                    &mut st,
                    CoverTarget::Movie(record_key.as_str()),
                    &choices,
                    choice,
                );
            });
    }

    // A shelf chosen in the series panel.
    {
        let weak = ui.as_weak();
        ui.global::<SeriesData>()
            .on_shelf_chosen(move |cover_key: SharedString, choice: i32| {
                let Some(ui) = weak.upgrade() else { return };
                let rc = app();
                let mut st = rc.borrow_mut();
                let Some(CoverTarget::Series(group)) = cover_target(cover_key.as_str()) else {
                    return;
                };
                let Some(choices) = shelf::choices_for_series(&st.catalog, group) else {
                    return;
                };
                choose_shelf(&ui, &mut st, CoverTarget::Series(group), &choices, choice);
            });
    }
}

/// A temporarily missing episode still owns its shelf preference. Use the
/// series that would exist if the files returned, since a missing episode
/// can be the only link between two providers. The browsing index stays
/// restricted to the visible catalogue and its filtered extras.
fn update_missing_series_shelf(
    catalog: &AxonDirectoryCatalog,
    extras: &BTreeMap<String, AxonCatalogRecord>,
    missing: &mut BTreeMap<String, AxonCatalogRecord>,
    visible: &[String],
    value: &str,
) -> Vec<String> {
    if missing.is_empty() {
        return Vec::new();
    }
    let restored = models::SeriesLinks::build(
        catalog
            .entries
            .values()
            .chain(extras.values())
            .chain(missing.values()),
        Path::new(&catalog.library_root),
    );
    let mut groups = HashSet::new();
    parallel::select(
        visible.iter(),
        128,
        |key| restored.key(&catalog.entries[key]),
        |id| {
            groups.insert(id);
        },
    );
    let mut edits = Vec::new();
    if groups.is_empty() {
        return edits;
    }
    parallel::select(
        missing.iter(),
        128,
        |(key, row)| {
            (row.shelf_genre() != value && restored.key(row).is_some_and(|id| groups.contains(&id)))
                .then(|| key.clone())
        },
        |key| edits.push(key),
    );
    shelf::apply_series_shelf(missing, &edits, value);
    edits
}

/// Applies a shelf chooser's choice (an index into `choices`) and reports where the title went.
pub(crate) fn choose_shelf(
    ui: &MainWindow,
    st: &mut AppState,
    target: CoverTarget<'_>,
    choices: &shelf::ShelfChoices,
    choice: i32,
) {
    let Some(value) = usize::try_from(choice)
        .ok()
        .and_then(|index| choices.values.get(index))
    else {
        return;
    };
    let group = match target {
        CoverTarget::Series(group) => Some(group.to_owned()),
        CoverTarget::Movie(key) => st
            .catalog
            .entries
            .get(key)
            .and_then(|record| st.catalog.series_links.key(record)),
    };
    let (title, now_on) = if let Some(group) = group {
        // Resolve membership once against the current display links. When
        // missing files return, provider conflicts may split this group.
        let mut members =
            shelf::series_member_keys(&st.catalog.entries, &st.catalog.series_links, &group);
        let hidden = shelf::series_member_keys(&st.hidden_extras, &st.catalog.series_links, &group);
        let changed = shelf::apply_series_shelf(&mut st.catalog.entries, &members, value);
        let hidden_changed = shelf::apply_series_shelf(&mut st.hidden_extras, &hidden, value);
        let missing = update_missing_series_shelf(
            &st.catalog,
            &st.hidden_extras,
            &mut st.missing_videos,
            &members,
            value.trim(),
        );
        if !changed && !hidden_changed && missing.is_empty() {
            return;
        }
        let label = series_title_and_shelf(&st.catalog, &members);
        members.extend(hidden);
        members.extend(missing);
        let keys: Vec<_> = members.iter().map(String::as_str).collect();
        queue_record_save(ui, st, &keys);
        label
    } else {
        let CoverTarget::Movie(key) = target else {
            return;
        };
        if !shelf::choose_shelf(&mut st.catalog, target, value) {
            return;
        }
        let Some(record @ AxonCatalogRecord::Movie { title, .. }) = st.catalog.entries.get(key)
        else {
            return;
        };
        let label = (
            shelf::movie_name(title, record.raw_filename()).to_owned(),
            shelf::shelf_of(record),
        );
        queue_record_save(ui, st, &[key]);
        label
    };
    refresh(ui, st);
    let how = if value.is_empty() { " (automatic)" } else { "" };
    set_status(ui, format!("{title} is now under {now_on}{how}."));
}

fn series_title_and_shelf(catalog: &AxonDirectoryCatalog, members: &[String]) -> (String, String) {
    let mut episodes: Vec<_> = members
        .iter()
        .map(|key| (key, &catalog.entries[key]))
        .collect();
    shelf::sort_series_episodes(&mut episodes);
    let (playback, genres) = shelf::SeriesPlayback::with_genres(&episodes, false);
    (playback.heading(&episodes).0.to_owned(), genres.shelf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        omdb::{self, FileFacts},
        parser,
        visibility::set_file_visibility,
    };

    #[test]
    fn restoring_a_missing_episode_cannot_reverse_a_series_genre_change_or_automatic_reset() {
        let episode = |name: &str| {
            let path = Path::new(name);
            let mut row = omdb::unmatched_record(
                &parser::parse_video_path(path, None),
                FileFacts::new(path, Default::default()),
                0,
            );
            row.set_shelf_genre("Comedy".into());
            row
        };
        let first = "Fern.S01E01.mkv";
        let second = "Fern.S01E02.mkv";
        let other = "Valley.S01E01.mkv";
        for value in ["Drama", ""] {
            let mut catalog = AxonDirectoryCatalog::default();
            catalog.entries.insert(second.to_owned(), episode(second));
            catalog.reindex_series();
            let group = catalog.series_links.key(&catalog.entries[second]).unwrap();
            let members =
                shelf::series_member_keys(&catalog.entries, &catalog.series_links, &group);
            let mut missing = BTreeMap::from([
                (first.to_owned(), episode(first)),
                (other.to_owned(), episode(other)),
            ]);
            missing.get_mut(first).unwrap().set_watched(true);
            let saved = *missing[first].fingerprint();
            assert!(shelf::choose_shelf(
                &mut catalog,
                CoverTarget::Series(&group),
                value
            ));
            let edits = update_missing_series_shelf(
                &catalog,
                &BTreeMap::new(),
                &mut missing,
                &members,
                value,
            );
            assert_eq!(edits, [first]);
            assert_eq!(missing[other].shelf_genre(), "Comedy");
            assert!(
                update_missing_series_shelf(
                    &catalog,
                    &BTreeMap::new(),
                    &mut missing,
                    &members,
                    value
                )
                .is_empty()
            );
            assert!(!catalog.entries.contains_key(first));
            let before = shelf::series_shelf(&catalog.entries.iter().collect::<Vec<_>>());
            assert!(set_file_visibility(
                &mut catalog.entries,
                &mut missing,
                first,
                saved,
                false
            ));
            assert!(catalog.entries[first].is_watched());
            assert_eq!(catalog.entries[first].shelf_genre(), value);
            assert_eq!(
                shelf::series_shelf(&catalog.entries.iter().collect::<Vec<_>>()),
                before
            );
        }
    }

    #[test]
    fn a_missing_provider_link_can_share_a_manual_shelf_but_a_conflicting_link_cannot() {
        let episode = |name: &str, imdb: &str| {
            let path = Path::new(name);
            let mut row = omdb::unmatched_record(
                &parser::parse_video_path(path, None),
                FileFacts::new(path, Default::default()),
                0,
            );
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_tvdb_id,
                ..
            } = &mut row
            else {
                panic!()
            };
            *series_imdb_id = imdb.to_owned();
            *series_tvdb_id = "77".into();
            row
        };
        let first = "Fern.S01E01.mkv";
        let second = "Fern.S01E02.mkv";
        let third = "Fern.S01E03.mkv";
        let mut catalog = AxonDirectoryCatalog::default();
        catalog.entries.insert(second.into(), episode(second, ""));
        catalog.reindex_series();
        let group = catalog.series_links.key(&catalog.entries[second]).unwrap();
        let members = shelf::series_member_keys(&catalog.entries, &catalog.series_links, &group);
        let mut missing = BTreeMap::from([(first.to_owned(), episode(first, "tt1000001"))]);
        let extras = BTreeMap::new();
        assert_eq!(
            update_missing_series_shelf(&catalog, &extras, &mut missing, &members, "Comedy"),
            [first]
        );
        assert_eq!(missing[first].shelf_genre(), "Comedy");
        missing.insert(third.into(), episode(third, "tt1000002"));
        assert!(
            update_missing_series_shelf(&catalog, &extras, &mut missing, &members, "Drama")
                .is_empty()
        );
        assert_eq!(missing[first].shelf_genre(), "Comedy");
        assert_eq!(missing[third].shelf_genre(), "");
    }
}
