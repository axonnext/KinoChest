//! Watched marks. A change is shown in place wherever the video appears, without moving the view.
use super::{
    AppState, BrowseData, CatalogRow, ItemActions, MainWindow, SeriesData, app,
    browse::{
        invalidate_catalog_menus,
        rows::{ROW_SERIES, format_series_counts, series_detail},
        sync_browse_and_stats,
    },
    covers::update_cover_watched,
    details::sync_details,
    refresh,
    saving::queue_record_save,
    series::page::{season_complete, series_subtitle_with_years},
    set_status,
};
use crate::Core::{
    models::{AxonCatalogRecord, AxonDirectoryCatalog},
    playback::PendingPlays,
    shelf::{self, Scope},
    unix_now,
};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::{cell::RefCell, collections::HashMap};

pub(super) fn register(ui: &MainWindow) {
    // The information page button and list checkboxes share this action.
    {
        let weak = ui.as_weak();
        ui.global::<ItemActions>()
            .on_toggle_watched(move |record_key: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                toggle_watched(&ui, record_key.as_str());
            });
    }
}

/// A watched action from the information page, list or context menu. Allowed during a scan: the
/// scan never writes the file, and its merge keeps the watched flag set here. The file is written
/// by the disk worker; a failure is reported when it comes back.
pub(super) fn toggle_watched(ui: &MainWindow, record_key: &str) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalog_folder.is_none() {
        return;
    }
    let Some(watched) = st
        .catalog
        .entries
        .get(record_key)
        .map(|record| !record.is_watched())
    else {
        set_status(ui, "That video is no longer in the catalogue.");
        refresh(ui, &mut st);
        return;
    };
    set_watched(ui, &mut st, record_key, watched);
}

/// One selection and one playback classification per watched edit.
struct WatchedSeries<'a> {
    cover: String,
    episodes: Vec<(&'a String, &'a AxonCatalogRecord)>,
    playback: shelf::SeriesPlayback<'a>,
}

impl<'a> WatchedSeries<'a> {
    fn for_record(catalog: &'a AxonDirectoryCatalog, key: &str) -> Option<Self> {
        let group = catalog.series_links.key(catalog.entries.get(key)?)?;
        let episodes = shelf::series_episodes(catalog, &group);
        let playback = shelf::SeriesPlayback::in_order(&episodes);
        Some(Self {
            cover: shelf::series_cover_key(&group),
            episodes,
            playback,
        })
    }

    /// A whole season may change in one click. Keep the selected tab,
    /// scroll position and open episode details intact.
    fn update_panel(
        &self,
        ui: &MainWindow,
        changed: &[&str],
        watched: bool,
        index: &RefCell<HashMap<String, usize>>,
        rows: &VecModel<CatalogRow>,
    ) {
        let series = ui.global::<SeriesData>();
        let mut panel = series.get_state();
        if !panel.visible || panel.cover_key.as_str() != self.cover {
            return;
        }
        let (_, _, years) = self.playback.heading(&self.episodes);
        panel.subtitle =
            series_subtitle_with_years(&self.episodes, self.playback.progress, years).into();
        panel.season_watched =
            season_complete(self.playback.primary(&self.episodes), &index.borrow());
        for &key in changed {
            let row = index.borrow().get(key).copied();
            if let Some(row) = row
                && let Some(mut data) = rows.row_data(row)
            {
                data.watched = watched;
                rows.set_row_data(row, data);
            }
        }
        series.set_state(panel);
    }
}

/// Sets a video's Watched flag after a manual choice or playback. See
/// [`set_watched_all`].
pub(crate) fn set_watched(
    ui: &MainWindow,
    st: &mut AppState,
    record_key: &str,
    watched: bool,
) -> bool {
    set_watched_all(ui, st, &[record_key], watched)
}

fn apply_watched_marks<'a>(
    ui: &MainWindow,
    catalog: &mut AxonDirectoryCatalog,
    plays: &mut PendingPlays,
    record_keys: &[&'a str],
    watched: bool,
) -> Vec<&'a str> {
    let mut changed = Vec::new();
    for &key in record_keys {
        // A batch can explicitly choose the existing value for some episodes.
        plays.override_watch(key);
        if let Some(record) = catalog.entries.get_mut(key)
            && record.is_watched() != watched
        {
            record.set_watched(watched);
            changed.push(key);
        }
    }
    // A player reply can change the action on an open menu, or advance
    // Continue Watching to another episode under the same series key.
    if !changed.is_empty() {
        invalidate_catalog_menus(ui);
    }
    changed
}

/// Sets the Watched flag of one title's videos: a video, or every episode of a series (Mark as
/// Watched in a series' context menu). Queues the save, and shows the change: the row (a movie's,
/// or the episodes' series') or cover is updated in place, which keeps the scroll position, along
/// with the series panel, the statistics, and the info page. A view whose contents depend on the
/// flag (a genre or All under Unwatched, Continue Watching) is rebuilt instead. Returns whether
/// anything changed: nothing does for videos no longer in the catalog or already `watched`.
pub(super) fn set_watched_all(
    ui: &MainWindow,
    st: &mut AppState,
    record_keys: &[&str],
    watched: bool,
) -> bool {
    let changed = apply_watched_marks(
        ui,
        &mut st.catalog,
        &mut st.pending_plays,
        record_keys,
        watched,
    );
    // Any of them stands for the title: its cover, or its row.
    let Some(&record_key) = changed.first() else {
        return false;
    };
    queue_record_save(ui, st, &changed);
    let now = unix_now();
    let scope = st.browse.displayed.1.clone();
    // Each missing score has its own row. A season command can change
    // several visible checkboxes as well as the season panel.
    if scope.follows_watched()
        || st.browse.recent.view_needs_refresh(&scope, now)
        || (scope == Scope::MissingRatings && changed.len() > 1)
    {
        refresh(ui, st);
        return true;
    }
    // The badge, list counts and open season must describe the same
    // episodes. Resolve and sort this show once after the edit.
    let series = WatchedSeries::for_record(&st.catalog, record_key);
    if ui.global::<BrowseData>().get_showing_shelf() {
        if let Some(series) = &series {
            let (complete, badge) = series.playback.progress.badge();
            update_cover_watched(&mut st.shelf, &series.cover, complete, badge);
        } else {
            update_cover_watched(
                &mut st.shelf,
                &shelf::movie_cover_key(record_key),
                watched,
                String::new(),
            );
        }
    } else {
        let row = st.browse.index.borrow().get(record_key).copied();
        let Some((row, mut data)) =
            row.and_then(|row| st.browse.rows.row_data(row).map(|data| (row, data)))
        else {
            refresh(ui, st);
            return true;
        };
        if data.kind == ROW_SERIES
            && let Some(series) = &series
        {
            let (counts, all_watched) = format_series_counts(
                &series.episodes,
                series.playback.progress,
                matches!(scope, Scope::Unmatched),
            );
            data.detail = series_detail(&counts, &data.episode_label).into();
            data.watched = all_watched;
        } else {
            data.watched = watched;
        }
        st.browse.rows.set_row_data(row, data);
    }
    if let Some(series) = series {
        series.update_panel(ui, &changed, watched, &st.series.index, &st.series.rows);
    }
    sync_browse_and_stats(ui, st, now, false);
    sync_details(ui, st);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        omdb::{self, FileFacts},
        parser,
    };
    use crate::MainWindow::offscreen::offscreen_window;
    use crate::ViewModels::{CatalogMenus, series::page::build_series_panel};
    use slint::ModelRc;
    use std::{path::Path, rc::Rc};

    #[test]
    fn season_marks_patch_existing_rows_like_a_full_rebuild_on_the_selected_tab() {
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let mut catalog = AxonDirectoryCatalog::default();
        let keys = [
            "Fern.S01E01.mkv",
            "Fern.S02E01.mkv",
            "Fern.S02E02.mkv",
            "Fern.S02E03.mkv",
        ];
        for key in keys {
            let path = Path::new(key);
            let row = omdb::unmatched_record(
                &parser::parse_video_path(path, None),
                FileFacts::new(path, Default::default()),
                0,
            );
            catalog.entries.insert(key.to_owned(), row);
        }
        catalog.reindex_series();
        let group = catalog.series_links.key(&catalog.entries[keys[0]]).unwrap();
        let tab = "Season 2";
        let view = build_series_panel(&catalog, &group, tab, |_| None).unwrap();
        let index = RefCell::new(view.index);
        let rows = Rc::new(VecModel::from(view.rows));
        let series = ui.global::<SeriesData>();
        series.set_rows(ModelRc::from(rows.clone()));
        series.set_state(view.state);
        assert_eq!(rows.row_count(), 3);
        let mut plays = PendingPlays::default();
        for (selected, watched, season_done) in [
            (&keys[1..], true, true),
            (&keys[..1], true, true),
            (&keys[2..], false, false),
            (&keys[..], false, false),
        ] {
            let changed = apply_watched_marks(&ui, &mut catalog, &mut plays, selected, watched);
            let show = WatchedSeries::for_record(&catalog, changed[0]).unwrap();
            show.update_panel(&ui, &changed, watched, &index, &rows);
            let expected = build_series_panel(&catalog, &group, tab, |_| None).unwrap();
            let panel = series.get_state();
            assert_eq!(panel.season_watched, season_done);
            assert_eq!(panel.season_watched, expected.state.season_watched);
            assert_eq!(panel.subtitle, expected.state.subtitle);
            assert_eq!(panel.tab_index, 1);
            assert_eq!(rows.iter().collect::<Vec<_>>(), expected.rows);
            assert_eq!(*index.borrow(), expected.index);
        }
        assert!(WatchedSeries::for_record(&catalog, "removed").is_none());
    }

    #[test]
    fn advancing_continue_watching_retires_the_menu_only_when_the_mark_changes() {
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let menus = ui.global::<CatalogMenus>();
        let mut catalog = AxonDirectoryCatalog::default();
        let mut plays = PendingPlays::default();
        let keys = ["Fern.S01E01.mkv", "Fern.S01E02.mkv", "Fern.S01E03.mkv"];
        for key in keys {
            let path = Path::new(key);
            let parsed = parser::parse_video_path(path, None);
            let facts = FileFacts::new(path, Default::default());
            let record = omdb::unmatched_record(&parsed, facts, 0);
            catalog.entries.insert(key.into(), record);
        }
        catalog.reindex_series();
        let group = catalog.series_links.key(&catalog.entries[keys[0]]).unwrap();
        apply_watched_marks(&ui, &mut catalog, &mut plays, &keys[..1], true);
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        assert_eq!(shelf::next_episode(&catalog, &group).unwrap(), keys[1]);
        let opened = menus.get_catalog_revision();
        apply_watched_marks(&ui, &mut catalog, &mut plays, &keys[1..2], true);
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        assert_eq!(shelf::next_episode(&catalog, &group).unwrap(), keys[2]);
        let advanced = menus.get_catalog_revision();
        assert_ne!(advanced, opened);
        apply_watched_marks(&ui, &mut catalog, &mut plays, &keys[..2], true);
        assert_eq!(menus.get_catalog_revision(), advanced);
    }
}
