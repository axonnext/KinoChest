//! The sidebar, the search box and the list: what the view shows, and the counts beside it.
use super::{
    AppState, BrowseData, CatalogMenus, CatalogRow, GenreEntry, LibraryData, MainWindow,
    SeriesData, StatisticsData, app,
    covers::{clear_shelf, layout_shelf_lines},
    details::open_details,
    imdb_search,
    series::enter_series,
    set_status,
    settings::queue_config_save,
    technical,
    visibility::check_library_files,
};
use crate::Core::{
    axon_store::Setting,
    models::{self, SortMode},
    shelf::{self, Scope, build_shelf_view, landing::episode_tab},
    unix_now,
};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Duration};

pub(super) mod rows;
use rows::build_catalog_view_with_hidden;

/// The list follows the search box once typing pauses for this long. Rebuilding and laying out
/// a list of thousands of videos on every keystroke let fast typing starve the window of frames.
pub(super) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

/// What Browse and the list show.
#[derive(Default)]
pub(super) struct BrowseState {
    /// The list model behind the virtualised ListView. It is refilled in place (never replaced),
    /// and single rows are updated in place for watched toggles. Empty while the shelf is shown.
    pub(super) rows: Rc<VecModel<CatalogRow>>,
    /// Row of every movie and episode currently shown, by record key.
    pub(super) index: RefCell<HashMap<String, usize>>,
    /// Restarted by every keystroke in the search box; applies the search when it fires.
    search_timer: slint::Timer,
    /// Search box edits are pending until the next rebuild. Actions must
    /// follow the rows the user can see during the debounce interval.
    pub(super) displayed: (SharedString, Scope),
    /// When the set of recently added movies or episodes can next change.
    pub(super) recent: shelf::RecentWindow,
    /// What Surprise Me picked last, so the next pick is another (see `surprise_me`).
    pub(super) last_surprise: Option<shelf::NextUp>,
    /// Independent movie and television genres for each group in Browse.
    pub(super) movie_genres: Rc<VecModel<GenreEntry>>,
    pub(super) tv_genres: Rc<VecModel<GenreEntry>>,
    pub(super) unwatched_movie_genres: Rc<VecModel<GenreEntry>>,
    pub(super) unwatched_tv_genres: Rc<VecModel<GenreEntry>>,
    pub(super) watched_movie_genres: Rc<VecModel<GenreEntry>>,
    pub(super) watched_tv_genres: Rc<VecModel<GenreEntry>>,
    pub(super) recent_movie_genres: Rc<VecModel<GenreEntry>>,
    pub(super) recent_tv_genres: Rc<VecModel<GenreEntry>>,
}

pub(super) fn register(ui: &MainWindow) {
    {
        let weak = ui.as_weak();
        ui.global::<BrowseData>().on_surprise(move || {
            if let Some(ui) = weak.upgrade() {
                surprise_me(&ui);
            }
        });
    }

    // Typing in the search box restarts a short timer; the list is rebuilt once typing pauses.
    {
        let weak = ui.as_weak();
        ui.global::<BrowseData>().on_search_edited(move || {
            let weak = weak.clone();
            app().borrow().browse.search_timer.start(
                slint::TimerMode::SingleShot,
                SEARCH_DEBOUNCE,
                move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_apply_filters();
                    }
                },
            );
        });
    }

    // Search applied, view button clicked, or sort order changed.
    {
        let weak = ui.as_weak();
        ui.global::<BrowseData>().on_updated(move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let mut st = rc.borrow_mut();
            // This rebuild uses the current search text, so a search still waiting for typing
            // to pause has nothing left to do (and would scroll the list back to the top).
            st.browse.search_timer.stop();
            let previous = st.browse.displayed.1.clone();
            sync_catalog(&ui, &mut st, unix_now());
            // Recheck on entering a watch-dependent view, including on
            // shares where change notifications may never arrive.
            if previous != st.browse.displayed.1 && st.browse.displayed.1.follows_watched() {
                check_library_files(&ui, &mut st);
            }
        });
    }

    // The List / Shelf switch: remembered in settings (Slint rebuilds the view right after).
    {
        let weak = ui.as_weak();
        ui.global::<BrowseData>()
            .on_view_switched(move |shelf_view: bool| {
                let Some(ui) = weak.upgrade() else { return };
                let rc = app();
                let mut st = rc.borrow_mut();
                st.config.shelf_view = shelf_view;
                st.settings.changes.changed(Setting::ShelfView);
                if let Err(err) = queue_config_save(&mut st, false) {
                    set_status(&ui, format!("This view will not be remembered: {err}."));
                }
            });
    }
}

/// What the view shows: the search text, and the scope the sidebar's choice and the search give
/// (see `Scope::from_ui`).
pub(super) fn view_scope(ui: &MainWindow, now: u64) -> (SharedString, Scope) {
    let browse = ui.global::<BrowseData>();
    let query = browse.get_query();
    let scope = Scope::from_ui(
        browse.get_tab(),
        &browse.get_genre(),
        browse.get_filter(),
        &query,
        now,
    );
    (query, scope)
}

/// A relative path can now identify another file, or a series another
/// set of episodes. Dismiss menus on the season page as well as in Browse.
pub(super) fn invalidate_catalog_menus(ui: &MainWindow) {
    let menus = ui.global::<CatalogMenus>();
    menus.set_catalog_revision(menus.get_catalog_revision().wrapping_add(1));
}

/// Replacing search results invalidates open result menus even when the
/// series key is unchanged. An exact match can disappear on a rescan,
/// leaving the same series in the list with a different matching episode.
pub(super) fn apply_view_filters(ui: &MainWindow, displayed: &mut (SharedString, Scope), now: u64) {
    let next = view_scope(ui, now);
    // Expiry and match updates can also change the episode behind a
    // filtered show without changing its cover key.
    let targeted = |scope: &Scope| {
        *scope == Scope::Everything
            || scope.targets_filtered_episode()
            || scope.names_next_episode()
    };
    if targeted(&displayed.1) || targeted(&next.1) {
        let menus = ui.global::<CatalogMenus>();
        menus.set_search_revision(menus.get_search_revision().wrapping_add(1));
    }
    *displayed = next;
}

/// Surprise Me: a random pick of what is next to watch among the titles the view shows (see
/// `shelf::next_to_watch`), opened: a movie's info page, or an episode's over its show's page, on
/// the episode's season. Not the same pick twice running while there is another.
fn surprise_me(ui: &MainWindow) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let (query, scope) = &st.browse.displayed;
    let choices = shelf::next_to_watch(&st.catalog, query, scope);
    let seed = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), ());
    let Some(pick) =
        shelf::surprise_pick(&choices, seed, st.browse.last_surprise.as_ref()).cloned()
    else {
        set_status(ui, "Everything here is watched.");
        return;
    };
    st.browse.last_surprise = Some(pick.clone());
    technical::clear_series(ui, &mut st);
    let series_page = ui.global::<SeriesData>();
    match pick {
        shelf::NextUp::Movie(key) => {
            let mut panel = series_page.get_state();
            if panel.visible {
                panel.visible = false;
                series_page.set_state(panel);
            }
            open_details(ui, &mut st, &key);
        }
        shelf::NextUp::Episode { series, episode } => {
            let tab = episode_tab(&st.catalog, &episode);
            enter_series(ui, &mut st, &series, tab, Some(&episode));
            open_details(ui, &mut st, &episode);
        }
    }
}

/// A non-interactive refresh can apply the newly typed query before the
/// single-shot timer fires. Consume it here, otherwise it will scroll the
/// fresh results back to the top and close a menu the user just opened.
pub(super) fn consume_pending_search(ui: &MainWindow, timer: &slint::Timer) {
    if timer.running() {
        timer.stop();
        ui.invoke_reset_browse_scroll();
    }
}

/// Rebuilds the view on screen (list rows, or shelves of covers) for the current search, genre,
/// and sort. Models are refilled in place; the other view's model is emptied, so its hidden list
/// instantiates nothing. A filter change can arrive before the next timer tick.
pub(super) fn sync_catalog(ui: &MainWindow, st: &mut AppState, now: u64) {
    if st.browse.recent.needs_refresh(now) {
        sync_recent_sidebar(ui, st, now);
    }
    consume_pending_search(ui, &st.browse.search_timer);
    let previous = st.browse.displayed.0.clone();
    apply_view_filters(ui, &mut st.browse.displayed, now);
    st.shelf
        .folded
        .change_query(&previous, &st.browse.displayed.0);
    let (query, scope) = st.browse.displayed.clone();
    let browse = ui.global::<BrowseData>();
    let sort = SortMode::from_index(browse.get_sort());
    browse.set_searching(matches!(scope, Scope::Everything));
    browse.set_title(scope.title().into());
    browse.set_unsorted_movies_view(
        matches!(&scope, Scope::MovieGenre { genre, .. } | Scope::TvGenre { genre, .. }
        if shelf::same_genre(genre, shelf::UNSORTED_SHELF)),
    );
    if matches!(scope, Scope::Unmatched) {
        imdb_search::show_breakdown(ui, &st.catalog);
    } else if scope == Scope::MissingRatings {
        imdb_search::show_rating_breakdown(ui, &st.catalog, &st.hidden_extras);
    }
    if browse.get_showing_shelf() {
        st.browse.rows.set_vec(Vec::new());
        st.browse.index.borrow_mut().clear();
        st.shelf.view = build_shelf_view(&st.catalog, &query, &scope, sort);
        st.shelf.headings = scope.headings();
        browse.set_shown(st.shelf.view.shown as i32);
        layout_shelf_lines(st);
    } else {
        clear_shelf(st);
        let view = build_catalog_view_with_hidden(
            &st.catalog,
            &st.hidden_extras,
            &st.imdb.notes,
            &query,
            &scope,
            sort,
        );
        browse.set_shown(view.shown as i32);
        st.browse.rows.set_vec(view.rows);
        *st.browse.index.borrow_mut() = view.index;
    }
}

/// Refills a sidebar genre list when its genres or counts changed.
fn sync_genre_list(model: &VecModel<GenreEntry>, genres: &[(String, usize)]) {
    let fresh: Vec<GenreEntry> = genres
        .iter()
        .map(|(genre, count)| GenreEntry {
            genre: genre.as_str().into(),
            count: *count as i32,
        })
        .collect();
    if model.iter().ne(fresh.iter().cloned()) {
        model.set_vec(fresh);
    }
}

/// Slint highlights the selected label by its exact text. A provider can
/// change its spelling on rescan without changing the active filter.
fn selected_genre_label<'a>(
    counts: &'a shelf::GenreCounts,
    tab: i32,
    genre: &str,
) -> Option<&'a str> {
    let genres = match tab {
        1 | 5 => &counts.movies,
        2 | 6 => &counts.television,
        _ => return None,
    };
    if matches!(tab, 5 | 6) {
        return (!genres.is_empty()).then_some("");
    }
    genres
        .iter()
        .find(|(name, _)| shelf::same_genre(name, genre))
        .map(|(name, _)| name.as_str())
}

pub(super) fn sync_genre_selection(ui: &MainWindow, counts: &shelf::GenreCounts, switch: bool) {
    let browse = ui.global::<BrowseData>();
    let tab = browse.get_tab();
    if !matches!(tab, 1 | 2 | 5 | 6) {
        return;
    }
    let old = browse.get_genre();
    if let Some(label) = selected_genre_label(counts, tab, old.as_str()) {
        if old.as_str() != label {
            browse.set_genre(label.into());
        }
    } else if switch {
        // An empty filter can fill again in the same library.
        browse.set_tab(0);
        browse.set_filter(0);
        browse.set_genre("".into());
    }
}

/// A clock tick can change Recently Added without changing any library totals.
fn sync_recent_sidebar(ui: &MainWindow, st: &mut AppState, now: u64) {
    let sidebar = shelf::sidebar_genres(&st.catalog, now);
    apply_sidebar(ui, st, now, false, sidebar);
}

fn apply_sidebar(
    ui: &MainWindow,
    st: &mut AppState,
    now: u64,
    switch: bool,
    sidebar: shelf::SidebarGenres,
) {
    let browse = ui.global::<BrowseData>();
    let filter = shelf::BrowseFilter::from_ui(browse.get_filter(), now);
    sync_genre_selection(ui, sidebar.of(filter), switch);
    let shelf::SidebarGenres {
        all: genres,
        unwatched: left,
        watched: seen,
        recent,
        window,
    } = sidebar;
    st.browse.recent = window;
    sync_genre_list(&st.browse.recent_movie_genres, &recent.movies);
    sync_genre_list(&st.browse.recent_tv_genres, &recent.television);
    browse.set_recent_movie_count(shelf::GenreCounts::total(&recent.movies) as i32);
    browse.set_recent_tv_count(shelf::GenreCounts::total(&recent.television) as i32);
    sync_genre_list(&st.browse.movie_genres, &genres.movies);
    sync_genre_list(&st.browse.tv_genres, &genres.television);
    sync_genre_list(&st.browse.unwatched_movie_genres, &left.movies);
    sync_genre_list(&st.browse.unwatched_tv_genres, &left.television);
    sync_genre_list(&st.browse.watched_movie_genres, &seen.movies);
    sync_genre_list(&st.browse.watched_tv_genres, &seen.television);
    browse.set_unwatched_movie_count(shelf::GenreCounts::total(&left.movies) as i32);
    browse.set_unwatched_tv_count(shelf::GenreCounts::total(&left.television) as i32);
    browse.set_watched_movie_count(shelf::GenreCounts::total(&seen.movies) as i32);
    browse.set_watched_tv_count(shelf::GenreCounts::total(&seen.television) as i32);
}

/// The sidebar, footer and scan results must describe the same set of videos.
pub(super) fn sync_browse_and_stats(
    ui: &MainWindow,
    st: &mut AppState,
    now: u64,
    switch: bool,
) -> models::LibraryStats {
    let (sidebar, stats, partly_watched) = shelf::browse_summary(&st.catalog, now);
    apply_sidebar(ui, st, now, switch, sidebar);
    let browse = ui.global::<BrowseData>();
    browse.set_total(st.catalog.entries.len() as i32);
    browse.set_movie_count(stats.movie_count as i32);
    browse.set_series_count(stats.series_count as i32);
    browse.set_episode_count(stats.episode_count as i32);
    browse.set_unmatched_count(stats.unmatched_count as i32);
    browse.set_missing_rating_count(stats.missing_rating_count as i32);
    browse.set_partly_watched_count(partly_watched as i32);
    let statistics = ui.global::<StatisticsData>();
    statistics.set_movies_size(stats.movies_size.label().into());
    statistics.set_television_size(stats.television_size.label().into());
    statistics.set_total_size(stats.total_size().label().into());
    ui.global::<LibraryData>()
        .set_opened(st.catalog_folder.is_some());
    stats
}

/// Recheck the clock without scanning the catalog on idle ticks. A search reaches the whole
/// library, so only rebuild the rows or covers when Recently Added is actually on display.
pub(super) fn refresh_recent_if_due(ui: &MainWindow, st: &mut AppState, now: u64) {
    if !st.browse.recent.needs_refresh(now) {
        return;
    }
    // Read the old deadlines before refreshing the sidebar advances both of them.
    let rebuild = st
        .browse
        .recent
        .view_needs_refresh(&st.browse.displayed.1, now);
    sync_recent_sidebar(ui, st, now);
    if rebuild {
        sync_catalog(ui, st, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_highlight_follows_the_current_genre_spelling_in_its_own_section() {
        let counts = shelf::GenreCounts {
            movies: vec![("Épopée".into(), 1)],
            television: vec![("ÉPOPÉE".into(), 2)],
        };
        assert_eq!(selected_genre_label(&counts, 1, "épopée"), Some("Épopée"));
        assert_eq!(selected_genre_label(&counts, 2, "épopée"), Some("ÉPOPÉE"));
        assert_eq!(selected_genre_label(&counts, 1, "Epopee"), None);
        assert_eq!(selected_genre_label(&counts, 6, ""), Some(""));
        assert_eq!(
            selected_genre_label(&shelf::GenreCounts::default(), 6, ""),
            None
        );
    }
}
