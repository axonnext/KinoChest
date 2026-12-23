//! The info page of a movie or an episode, and the check of the file behind it.
use super::{
    AppState, DetailsData, DetailsState, ItemActions, MainWindow, SeriesData, app,
    browse::invalidate_catalog_menus,
    covers::{PosterInfo, poster_info, want_poster},
    in_background, refresh,
    selection::ViewSelection,
    technical,
    visibility::check_library_files,
};
use crate::Core::{background::Kind::Interactive, merge, models::library_path};
use slint::{ComponentHandle, SharedString};

pub(super) mod page;
use page::details_with_poster;

/// The info page that is open.
#[derive(Default)]
pub(super) struct InfoState {
    /// Bumped per info page file check; only the latest check may update the page.
    check: u64,
    /// The poster identity the info page shows, as of its last build.
    pub(super) poster: String,
}

pub(super) fn register(ui: &MainWindow) {
    {
        let weak = ui.as_weak();
        ui.global::<ItemActions>()
            .on_open_details(move |record_key: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                open_details(&ui, &mut app().borrow_mut(), record_key.as_str());
            });
    }
}

/// Resolve a show's episode list once for both its poster and the
/// details page. Slint images stay on the interface thread.
fn details_and_poster(
    st: &AppState,
    key: &str,
    missing: bool,
) -> Option<(DetailsState, PosterInfo)> {
    let mut poster = None;
    let state = details_with_poster(&st.catalog, key, missing, |kind, url, id| {
        let info = poster_info(st, kind, url, id);
        let image = info.image.clone();
        poster = Some(info);
        image
    })?;
    Some((state, poster?))
}

/// Opens one entry's info page, centred over the window: Info in the list, Episode Info on an
/// episode in the series panel (over the panel), or a movie's cover double-clicked on the shelf.
pub(super) fn open_details(ui: &MainWindow, st: &mut AppState, record_key: &str) {
    let Some((state, info)) = details_and_poster(st, record_key, false) else {
        return;
    };
    ui.global::<DetailsData>().set_state(state);
    st.details.poster = info.identity.clone();
    want_poster(ui, st, &info);
    check_details_file(ui, st);
}

/// Keeps an open info page in step with the catalog, closing it if its entry is gone. The page
/// of a file that has left waits for the next scan (see [`ViewSelection::apply`]). The last
/// file check for the entry is kept; checks run in the background.
pub(super) fn sync_details(ui: &MainWindow, st: &mut AppState) {
    let details_page = ui.global::<DetailsData>();
    let mut details = details_page.get_state();
    if !details.visible {
        return;
    }
    let key = details.record_key.to_string();
    match details_and_poster(st, &key, details.file_missing) {
        Some((state, info)) => {
            details_page.set_state(state);
            st.details.poster = info.identity.clone();
            want_poster(ui, st, &info);
        }
        _ if details.file_missing && st.missing_videos.contains_key(&key) => {}
        _ => {
            details.visible = false;
            details_page.set_state(details);
        }
    }
}

/// Check the selected file and its headers together, off the event thread.
/// A newer check, library switch or changed entry invalidates a delayed result.
pub(super) fn check_details_file(ui: &MainWindow, st: &mut AppState) {
    let details_page = ui.global::<DetailsData>();
    let details = details_page.get_state();
    if !details.visible {
        return;
    }
    st.details.check += 1;
    let check = st.details.check;
    let key = details.record_key.to_string();
    let (Some(folder), Some(record)) = (st.catalog_folder.clone(), st.catalog.entries.get(&key))
    else {
        details_page.set_technical(technical::details_message(
            "No library file is available.",
            details.is_episode,
        ));
        return;
    };
    let generation = st.catalog_generation;
    let expected = *record.fingerprint();
    let root_id = st.catalog.root_identity.clone();
    details_page.set_technical(technical::details_message(
        "Reading file information…",
        details.is_episode,
    ));
    if !in_background(ui, Interactive, move || {
        let missing = !library_path(&folder, &key).is_file();
        let report = (!missing)
            .then(|| crate::Core::technical::file_report(&folder, &root_id, &key, expected));
        move |ui: &MainWindow| {
            let rc = app();
            let mut st = rc.borrow_mut();
            if st.details.check != check
                || st.catalog_generation != generation
                || st.catalog.root_identity != root_id
                || st.catalog.entries.get(&key).map(|r| *r.fingerprint()) != Some(expected)
            {
                return;
            }
            if missing {
                check_library_files(ui, &mut st);
            }
            technical::show_checked_file(ui, &mut st, &key, report);
        }
    }) {
        ui.global::<DetailsData>()
            .set_technical(technical::details_message(
                "Unable to start reading file information.",
                details.is_episode,
            ));
    }
}

/// A failed launch can affect either open page, or both for the same episode.
pub(super) fn mark_details_file_missing(ui: &MainWindow, key: &str) {
    let rc = app();
    let mut st = rc.borrow_mut();
    check_library_files(ui, &mut st);
    technical::mark_series_file_missing(ui, &mut st.series.request, key);
    let details_page = ui.global::<DetailsData>();
    let mut details = details_page.get_state();
    if details.visible && details.record_key.as_str() == key {
        // A presence check started before the failed launch may still be
        // waiting in the event queue. Its earlier answer is obsolete.
        st.details.check += 1;
        details.file_missing = true;
        details_page.set_technical(Default::default());
        details_page.set_state(details);
    }
}

/// A correction can change the show behind a cover and its menu. Imports
/// and reviewed matches can also invalidate a pending file check by changing
/// the catalogue generation. Recheck an open page against the current file.
pub(super) fn refresh_after_matches(ui: &MainWindow, st: &mut AppState, selection: ViewSelection) {
    invalidate_catalog_menus(ui);
    selection.apply(ui, st, &merge::MergeSummary::default());
    let target = selection.corrected_episode_return(ui, &st.catalog);
    if let Some((tab, _)) = &target {
        st.series.tab.clone_from(tab);
    }
    refresh(ui, st);
    if let Some((_, key)) = target
        && let Some(row) = st.series.index.borrow().get(key).copied()
        && let Ok(row) = i32::try_from(row)
    {
        ui.global::<SeriesData>().set_reveal_row(row);
    }
    check_details_file(ui, st);
}
