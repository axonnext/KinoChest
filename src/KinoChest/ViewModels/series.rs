//! A show's page: its seasons, its episodes and the details the services still owe it.
use super::{
    AppState, BrowseData, CatalogRow, CoversData, MainWindow, SeriesData, app,
    browse::sync_catalog,
    covers::{poster_info, want_poster},
    details::open_details,
    in_background,
    saving::queue_record_save,
    selection::SelectedVideo,
    technical,
    watched::set_watched_all,
    with_state_later,
};
use crate::Core::{
    background::Kind::Maintenance,
    lookup::{SeriesAsk, SeriesFound},
    merge,
    metadata::fill_series_gaps,
    models::{AxonDirectoryCatalog, PosterKind, SortMode},
    shelf::{CoverTarget, cover_target, landing::series_landing},
    tmdb::TmdbToken,
    tvdb::TvdbCredentials,
    unix_now,
};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::atomic::Ordering,
};

pub(super) mod page;
use page::{SeriesPage, build_series_page, season_mark_keys};

/// The show's page that is open, and what its show was asked for.
#[derive(Default)]
pub(super) struct SeriesState {
    pub(super) request: Option<technical::SeriesRequest>,
    /// The series panel's episode rows (refilled in place), and each episode's row by key.
    pub(super) rows: Rc<VecModel<CatalogRow>>,
    pub(super) index: RefCell<HashMap<String, usize>>,
    /// The series panel's chosen season tab ("Season 2"); empty for the first.
    pub(super) tab: String,
    /// The poster identity the series panel shows, as of its last build.
    pub(super) poster: String,
    /// The series (by group key) whose page was shown without what the series is about or
    /// IMDb's rating of it, and that were asked for it this session (see `ask_series`): each
    /// is asked once.
    pub(super) asked: HashSet<String>,
}

pub(super) fn register(ui: &MainWindow) {
    // A cover was double-clicked (see `open_cover`).
    {
        let weak = ui.as_weak();
        ui.global::<CoversData>()
            .on_opened(move |key: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                open_cover(&ui, key.as_str());
            });
    }

    {
        let weak = ui.as_weak();
        ui.global::<SeriesData>().on_closed(move || {
            if let Some(ui) = weak.upgrade() {
                with_state_later(&ui, |ui, st| {
                    // A new show may have opened before this callback runs.
                    if !ui.global::<SeriesData>().get_state().visible {
                        technical::clear_series(ui, st);
                    }
                });
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.global::<SeriesData>().on_file_chosen(move || {
            if let Some(ui) = weak.upgrade() {
                with_state_later(&ui, technical::sync_series);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.global::<SeriesData>().on_tab_chosen(move |index: i32| {
            let Some(ui) = weak.upgrade() else { return };
            choose_season(&ui, index);
        });
    }

    // Mark Season N as Watched in the series panel.
    {
        let weak = ui.as_weak();
        ui.global::<SeriesData>().on_season_watched(move || {
            let Some(ui) = weak.upgrade() else { return };
            mark_season(&ui);
        });
    }
}

/// A season's tab chosen in the series panel: its episodes replace the others.
fn choose_season(ui: &MainWindow, index: i32) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let panel = ui.global::<SeriesData>().get_state();
    let Some(label) = usize::try_from(index)
        .ok()
        .and_then(|index| panel.tabs.row_data(index))
    else {
        return;
    };
    if st.series.tab != label.as_str() {
        technical::clear_series(ui, &mut st);
    }
    st.series.tab = label.to_string();
    sync_series_panel(ui, &mut st);
}

/// Keep the button for a moved episode attached to the same file. The
/// subsequent refresh still rebuilds if the season or row order changed.
/// A replacement at the same path must lose the original button too.
pub(super) fn rebind_episode_rows(
    rows: &VecModel<CatalogRow>,
    previous: Vec<Option<SelectedVideo>>,
    catalog: &AxonDirectoryCatalog,
    summary: &merge::MergeSummary,
) {
    for (index, video) in previous.into_iter().enumerate() {
        let Some(key) = video.as_ref().and_then(|v| v.destination(catalog, summary)) else {
            rows.set_vec(Vec::new());
            return;
        };
        if let Some(mut row) = rows.row_data(index)
            && row.record_key.as_str() != key
        {
            row.record_key = key.into();
            rows.set_row_data(index, row);
        }
    }
}

/// Keep existing episode buttons in place when a scan adds later episodes.
/// Rebuild the list if an earlier row no longer names its file.
pub(super) fn refresh_episode_rows(model: &VecModel<CatalogRow>, rows: Vec<CatalogRow>) {
    let existing = model.row_count();
    if existing > rows.len()
        || model
            .iter()
            .zip(&rows)
            .any(|(old, new)| old.record_key != new.record_key)
    {
        model.set_vec(rows);
        return;
    }
    let mut incoming = rows.into_iter();
    for (index, row) in incoming.by_ref().take(existing).enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
    if incoming.len() > 0 {
        model.extend(incoming);
    }
}

/// Opens (or refreshes) the series panel for a series, on the chosen season's tab; closes it
/// when the series is gone.
fn show_series_panel(ui: &MainWindow, st: &mut AppState, group_key: &str) {
    let mut info = None;
    let tab = st.series.tab.clone();
    let view = build_series_page(
        &st.catalog,
        &st.hidden_extras,
        &st.imdb.notes,
        group_key,
        &tab,
        |(url, imdb_id)| {
            let found = poster_info(st, PosterKind::Show, url.clone(), imdb_id.clone());
            let image = found.image.clone();
            info = Some(found);
            image
        },
    );
    let series = ui.global::<SeriesData>();
    match view {
        Some(page) => {
            let request = series_request(st, group_key, &page);
            let view = page.panel;
            drop(page.episodes);
            // Remember the season actually shown, including a fallback selected
            // when the previous season disappeared during a rescan.
            st.series.tab = view
                .state
                .tabs
                .row_data(view.state.tab_index as usize)
                .unwrap_or_default()
                .to_string();
            refresh_episode_rows(&st.series.rows, view.rows);
            *st.series.index.borrow_mut() = view.index;
            series.set_state(view.state);
            technical::sync_series(ui, st);
            if let Some(info) = info {
                st.series.poster = info.identity.clone();
                want_poster(ui, st, &info);
            }
            if let Some((ask, plot, rating)) = request {
                ask_series(ui, st, group_key, ask, plot, rating);
            }
        }
        None => {
            let mut panel = series.get_state();
            panel.visible = false;
            series.set_state(panel);
            st.series.rows.set_vec(Vec::new());
            st.series.index.borrow_mut().clear();
            st.series.poster.clear();
        }
    }
}

fn series_request(
    st: &AppState,
    group: &str,
    page: &SeriesPage<'_>,
) -> Option<(SeriesAsk, bool, bool)> {
    let plot =
        page.panel.state.plot.is_empty() && !st.series.asked.contains(&format!("plot:{group}"));
    let rating = page.panel.state.imdb_rating.is_empty()
        && !st.series.asked.contains(&format!("rating:{group}"));
    if !plot && !rating {
        return None;
    }
    let ask = SeriesAsk::new(
        page.episodes.iter().map(|(_, episode)| *episode),
        &st.config.omdb_api_key,
        TvdbCredentials::new(&st.config.tvdb_api_key, &st.config.tvdb_pin),
        TmdbToken::new(&st.config.tmdb_read_access_token),
        plot,
        rating,
        st.metadata.cancel.clone(),
    )?;
    Some((ask, plot, rating))
}

/// A series' page shown without what the series is about (`plot`) or IMDb's rating of it
/// (`rating`), because its episodes were catalogued before they were kept or the services had
/// none then: asks the services that identified the series for what it lacks, in the
/// background, once a session (again after a failure), and keeps the answers on every episode
/// of the series (see `series_found`).
fn ask_series(
    ui: &MainWindow,
    st: &mut AppState,
    group: &str,
    ask: SeriesAsk,
    plot: bool,
    rating: bool,
) {
    if plot {
        st.series.asked.insert(format!("plot:{group}"));
    }
    if rating {
        st.series.asked.insert(format!("rating:{group}"));
    }
    let group = group.to_string();
    let generation = st.catalog_generation;
    let cancel = st.metadata.cancel.clone();
    let requested_group = group.clone();
    let started = in_background(ui, Maintenance, move || {
        let found = ask.ask_with_retry();
        move |ui: &MainWindow| {
            if !cancel.load(Ordering::Relaxed) {
                series_found(ui, &group, generation, plot, rating, found);
            }
        }
    });
    if !started {
        if plot {
            st.series.asked.remove(&format!("plot:{requested_group}"));
        }
        if rating {
            st.series.asked.remove(&format!("rating:{requested_group}"));
        }
    }
}

/// What a series' page was shown without, as asked: kept on every episode of the series, if the
/// library it was asked in is still open, and shown if its page still is. Nothing found leaves
/// the page as it is; a failure lets the next showing of the page ask again.
fn series_found(
    ui: &MainWindow,
    group: &str,
    generation: u64,
    plot: bool,
    rating: bool,
    found: Result<(SeriesFound, bool, bool), String>,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalog_generation != generation {
        return;
    }
    let (found, retry_plot, retry_rating) = match found {
        Ok(found) => found,
        Err(_) => {
            if plot {
                st.series.asked.remove(&format!("plot:{group}"));
            }
            if rating {
                st.series.asked.remove(&format!("rating:{group}"));
            }
            return;
        }
    };
    let (changed, rating_changed) = fill_series_gaps(&mut st.catalog, group, &found);
    if !changed.is_empty() {
        let keys: Vec<_> = changed.iter().map(String::as_str).collect();
        queue_record_save(ui, &mut st, &keys);
        if rating_changed
            && SortMode::from_index(ui.global::<BrowseData>().get_sort()) == SortMode::RatingHigh
        {
            sync_catalog(ui, &mut st, unix_now());
        }
        sync_series_panel(ui, &mut st);
    }
    // Leave failed fields eligible for a later opening, after refreshing
    // the panel so a transient error cannot start an immediate retry loop.
    if retry_plot && plot {
        st.series.asked.remove(&format!("plot:{group}"));
    }
    if retry_rating && rating {
        st.series.asked.remove(&format!("rating:{group}"));
    }
}

/// Keeps an open series panel in step with the catalog. The page of a show whose files have all
/// left waits for the next scan (see `waiting_views`).
pub(super) fn sync_series_panel(ui: &MainWindow, st: &mut AppState) {
    let series = ui.global::<SeriesData>();
    let panel = series.get_state();
    if !panel.visible {
        return;
    }
    if st
        .waiting_views
        .as_ref()
        .is_some_and(|views| views.show_waits(&panel.cover_key, &st.missing_videos))
    {
        return;
    }
    match cover_target(panel.cover_key.as_str()) {
        Some(CoverTarget::Series(group)) => {
            // Another episode may have supplied a higher-priority provider ID.
            let group = st.catalog.series_links.display_group(group).to_owned();
            show_series_panel(ui, st, &group);
        }
        _ => {
            let mut panel = panel;
            panel.visible = false;
            series.set_state(panel);
        }
    }
}

/// Only a fresh navigation requests a scroll. A catalogue or ratings
/// refresh must leave the reader where they scrolled in the season.
pub(super) fn enter_series(
    ui: &MainWindow,
    st: &mut AppState,
    group: &str,
    tab: String,
    target: Option<&str>,
) {
    st.series.tab = tab;
    show_series_panel(ui, st, group);
    let row = target
        .and_then(|key| st.series.index.borrow().get(key).copied())
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(0);
    ui.global::<SeriesData>().set_reveal_row(row);
}

/// A cover double-clicked, Episodes (a series' button in the list), or Info in a series' context
/// menu. Filtered results and episode searches open the displayed season.
/// Continue Watching opens the next episode. A plain show starts at its first season.
pub(super) fn open_cover(ui: &MainWindow, key: &str) {
    let rc = app();
    let mut st = rc.borrow_mut();
    match cover_target(key) {
        Some(CoverTarget::Movie(record_key)) => open_details(ui, &mut st, record_key),
        Some(CoverTarget::Series(group)) => {
            technical::clear_series(ui, &mut st);
            let (query, scope) = &st.browse.displayed;
            let (tab, target) = series_landing(&st.catalog, group, scope, query);
            enter_series(ui, &mut st, group, tab, target.as_deref());
        }
        None => {}
    }
}

/// Mark the selected season using the same episode selection as the show.
fn mark_season(ui: &MainWindow) {
    let panel = ui.global::<SeriesData>().get_state();
    if !panel.visible || panel.season_watched {
        return;
    }
    let Some(CoverTarget::Series(group)) = cover_target(panel.cover_key.as_str()) else {
        return;
    };
    let rc = app();
    let mut st = rc.borrow_mut();
    let listed = season_mark_keys(
        &st.catalog,
        group,
        &st.series.tab,
        &st.series.index.borrow(),
    );
    let keys: Vec<&str> = listed.iter().map(String::as_str).collect();
    set_watched_all(ui, &mut st, &keys, true);
}
