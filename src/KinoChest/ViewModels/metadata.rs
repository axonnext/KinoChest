//! Background checks for ratings, movie collections and critics' scores: one pass of each at a time,
//! and none once the library or the keys they were started with are gone.
use super::{
    AppState, ImdbData, MainWindow, app, imdb_search, in_background, match_review, refresh,
    saving::queue_record_save, set_status,
};
use crate::Core::{
    background::Kind::Maintenance, collections, imdb_data, metadata::MetadataChecks,
    models::AppConfig, scores, tmdb::TmdbToken, unix_now,
};
use slint::ComponentHandle;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The passes that fill in ratings, collections and scores in the background.
#[derive(Default)]
pub(super) struct MetadataState {
    pub(super) cancel: Arc<AtomicBool>,
    /// IMDb's ratings file as last downloaded this session, which serves the passes within a
    /// day of it (see `refresh_imdb`).
    pub(super) ratings: Option<Arc<imdb_data::Ratings>>,
    /// A pass over IMDb's files is running: one at a time.
    pub(super) imdb_asking: bool,
    /// A pass over IMDb's files failed and was said in a message: later failures this session
    /// are not.
    imdb_failure_said: bool,
    /// A pass asking TMDB which series of movies the movies are in is running: one at a time
    /// (see `refresh_collections`).
    collections_asking: bool,
    /// Such a pass stopped short and was said in a message: later ones this session are not.
    collections_failure_said: bool,
    /// A pass asking OMDb for movies' Rotten Tomatoes and Metacritic scores is running: one at a
    /// time (see `refresh_scores`).
    scores_asking: bool,
    /// Such a pass stopped short and was said in a message: later ones this session are not.
    scores_failure_said: bool,
}

/// Keep the automatic check separate from the cancellable, user-requested search.
fn set_imdb_check(ui: &MainWindow, st: &mut AppState, active: bool) {
    st.metadata.imdb_asking = active;
    ui.global::<ImdbData>().set_checking(active);
}

fn can_check_ratings(st: &AppState) -> bool {
    !st.metadata.imdb_asking
        && st.imdb.running.is_none()
        && st.review.checking.is_none()
        && st.review.open.is_none()
        && st.catalog_folder.is_some()
}

fn collection_token(st: &AppState) -> Option<TmdbToken> {
    if st.metadata.collections_asking || st.catalog_folder.is_none() {
        return None;
    }
    let token = TmdbToken::new(&st.config.tmdb_read_access_token);
    token.is_set().then_some(token)
}

fn can_check_scores(st: &AppState) -> bool {
    !st.metadata.scores_asking && st.catalog_folder.is_some() && !st.config.omdb_api_key.is_empty()
}

pub(super) enum MetadataRefresh {
    Library,
    ApprovedMatches,
}

/// Use a single snapshot of the clock and one ordered traversal for the
/// initial requests. Follow-ups need only the service that just finished.
pub(super) fn refresh_metadata(ui: &MainWindow, st: &mut AppState, reason: MetadataRefresh) {
    let now = unix_now();
    let token = collection_token(st);
    let checks = MetadataChecks {
        ratings: matches!(reason, MetadataRefresh::Library) && can_check_ratings(st),
        collections: token.is_some(),
        scores: can_check_scores(st),
    };
    let plan = checks.plan(&st.catalog, now);
    match reason {
        MetadataRefresh::Library => {
            start_ratings(ui, st, now, imdb_data::DailyPass::default(), plan.ratings);
            if let Some(token) = token {
                start_collections(ui, st, now, token, plan.collections);
            }
            start_scores(ui, st, now, plan.scores);
        }
        MetadataRefresh::ApprovedMatches => {
            // A review already owns its IMDb pass. Retain the original
            // priority of scores ahead of collections on approval.
            start_scores(ui, st, now, plan.scores);
            if let Some(token) = token {
                start_collections(ui, st, now, token, plan.collections);
            }
        }
    }
}

/// Takes IMDb's own ratings for the open library when any are due, and looks for the IMDb IDs of
/// the episodes OMDb gave none (see `imdb_data`): in the background, one pass at a time, with
/// IMDb's ratings file from earlier in the session while it stands. Called when a library has
/// opened, after a scan, and after Fix Match; downloads nothing when nothing is due.
pub(super) fn refresh_imdb(ui: &MainWindow, st: &mut AppState) {
    continue_imdb(ui, st, imdb_data::DailyPass::default());
}

fn continue_imdb(ui: &MainWindow, st: &mut AppState, pass: imdb_data::DailyPass) {
    let now = unix_now();
    if !can_check_ratings(st) || now == 0 {
        return;
    }
    let wanted = pass.wanted(&st.catalog, now);
    start_ratings(ui, st, now, pass, wanted);
}

fn start_ratings(
    ui: &MainWindow,
    st: &mut AppState,
    now: u64,
    pass: imdb_data::DailyPass,
    wanted: imdb_data::Wanted,
) {
    if wanted.is_empty() {
        return;
    }
    let standing = st.metadata.ratings.clone();
    let generation = st.catalog_generation;
    let cancel = st.metadata.cancel.clone();
    let started = in_background(ui, Maintenance, move || {
        let found = imdb_data::ask(&wanted, standing, now, &cancel);
        move |ui: &MainWindow| {
            if !cancel.load(Ordering::Relaxed) {
                imdb_found(ui, generation, found, pass);
            }
        }
    });
    set_imdb_check(ui, st, started);
}

/// IMDb's answers, for the library they were asked for: kept in its records (see
/// `imdb_data::apply_with_hidden`) and saved, and what shows them refreshed when a rating or an episode's
/// IMDb page changed. Records that came meanwhile (a scan's, or another library's) have a pass of
/// their own, with the same ratings. A failure is said once a session; the next pass tries again.
fn imdb_found(
    ui: &MainWindow,
    generation: u64,
    found: Result<(imdb_data::Found, Option<String>), String>,
    mut pass: imdb_data::DailyPass,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    set_imdb_check(ui, &mut st, false);
    let (found, problem) = match found {
        Ok(found) => found,
        Err(why) => {
            if st.catalog_generation != generation {
                refresh_imdb(ui, &mut st);
                return;
            }
            if !std::mem::replace(&mut st.metadata.imdb_failure_said, true) {
                set_status(
                    ui,
                    format!(
                        "IMDb's ratings could not be taken: {why}. They are tried again after \
                         the next scan, or when a library opens."
                    ),
                );
            }
            return;
        }
    };
    if let Some(ratings) = &found.ratings {
        st.metadata.ratings = Some(ratings.clone());
    }
    if st.catalog_generation == generation {
        let AppState {
            catalog,
            hidden_extras,
            ..
        } = &mut *st;
        let was_blocked = pass.has_conflicts();
        let (shown, changed) =
            imdb_data::apply_with_hidden(catalog, hidden_extras, &found, &mut pass);
        if !was_blocked && pass.has_conflicts() {
            set_status(
                ui,
                "IMDb episode numbers conflict with saved matches. Check the affected files in Missing Ratings.",
            );
        }
        if !changed.is_empty() {
            let keys: Vec<_> = changed.iter().map(String::as_str).collect();
            queue_record_save(ui, &mut st, &keys);
        }
        if shown {
            refresh(ui, &mut st);
        }
    }
    if st.catalog_generation == generation
        && let Some(why) = problem
    {
        set_status(ui, format!("Some IMDb data could not be updated. {why}"));
        return;
    }
    if st.catalog_generation == generation {
        continue_imdb(ui, &mut st, pass);
    } else {
        refresh_imdb(ui, &mut st);
    }
}

/// Asks TMDB which series of movies the open library's movies are in, where that is due (see
/// `collections`): in the background, one pass at a time, when TMDB's token is set. Called when a
/// library has opened, after a scan, and after Fix Match; asks nothing when nothing is due.
fn refresh_collections(ui: &MainWindow, st: &mut AppState) {
    let Some(token) = collection_token(st) else {
        return;
    };
    let now = unix_now();
    if now == 0 {
        return;
    }
    let wanted = collections::wanted(&st.catalog, now);
    start_collections(ui, st, now, token, wanted);
}

fn start_collections(
    ui: &MainWindow,
    st: &mut AppState,
    now: u64,
    token: TmdbToken,
    wanted: Vec<collections::Asked>,
) {
    if wanted.is_empty() {
        return;
    }
    let generation = st.catalog_generation;
    let cancel = st.metadata.cancel.clone();
    st.metadata.collections_asking = in_background(ui, Maintenance, move || {
        let found = collections::ask(token, wanted, now, cancel.clone());
        move |ui: &MainWindow| {
            if !cancel.load(Ordering::Relaxed) {
                collections_found(ui, generation, found);
            }
        }
    });
}

/// TMDB's answers, for the library they were asked for: kept in its movies (see
/// `collections::apply_changes`) and saved, and the views sorted again when a movie's series changed.
/// Movies that came meanwhile (a scan's, or another library's) have a pass of their own; a pass
/// that stopped short is said once a session, and the rest are asked at the next pass.
fn collections_found(ui: &MainWindow, generation: u64, found: collections::Found) {
    let rc = app();
    let mut st = rc.borrow_mut();
    st.metadata.collections_asking = false;
    if st.catalog_generation == generation {
        let (moved, keys) = collections::apply_changes(&mut st.catalog, &found);
        if !keys.is_empty() {
            queue_record_save(ui, &mut st, &keys);
        }
        if moved {
            refresh(ui, &mut st);
        }
    }
    match found.stopped {
        Some(why) => {
            if !std::mem::replace(&mut st.metadata.collections_failure_said, true) {
                set_status(
                    ui,
                    format!(
                        "TMDB could not be asked which series some movies are in: {why}. They \
                         are asked again after the next scan, or when a library opens."
                    ),
                );
            }
        }
        None => refresh_collections(ui, &mut st),
    }
}

/// Asks OMDb for the Rotten Tomatoes and Metacritic scores of the open library's movies that were
/// catalogued before KinoChest kept them (see `scores`): in the background, one pass at a time,
/// when OMDb's key is set. Called when a library has opened, after a scan, and after Fix Match;
/// asks nothing when no movie is due.
fn refresh_scores(ui: &MainWindow, st: &mut AppState) {
    let now = unix_now();
    if !can_check_scores(st) || now == 0 {
        return;
    }
    let wanted = scores::wanted_at(&st.catalog, now);
    start_scores(ui, st, now, wanted);
}

fn start_scores(ui: &MainWindow, st: &mut AppState, now: u64, wanted: Vec<scores::Asked>) {
    if wanted.is_empty() {
        return;
    }
    let generation = st.catalog_generation;
    let api_key = st.config.omdb_api_key.clone();
    let cancel = st.metadata.cancel.clone();
    st.metadata.scores_asking = in_background(ui, Maintenance, move || {
        let found = scores::ask(api_key, wanted, now, cancel.clone());
        move |ui: &MainWindow| {
            if !cancel.load(Ordering::Relaxed) {
                scores_found(ui, generation, found);
            }
        }
    });
}

/// OMDb's answers, for the library they were asked for: kept in its movies (see `scores::apply_changes`)
/// and saved, and an open info page shows them. Movies that came meanwhile (a scan's, or another
/// library's) have a pass of their own; a pass that stopped short is said once a session, and the
/// rest are asked at the next pass.
fn scores_found(ui: &MainWindow, generation: u64, found: scores::Found) {
    let rc = app();
    let mut st = rc.borrow_mut();
    st.metadata.scores_asking = false;
    let keys = if st.catalog_generation == generation {
        scores::apply_changes(&mut st.catalog, &found)
    } else {
        Vec::new()
    };
    if !keys.is_empty() {
        queue_record_save(ui, &mut st, &keys);
        // The same reply may fill a genre, rating, runtime or poster.
        refresh(ui, &mut st);
    }
    match found.stopped {
        Some(why) => {
            if !std::mem::replace(&mut st.metadata.scores_failure_said, true) {
                set_status(
                    ui,
                    format!(
                        "OMDb could not be asked for some movies’ genres and critic \
                         scores: {why}. KinoChest retries after a pause when a scan finishes or a \
                         library opens."
                    ),
                );
            }
        }
        None => refresh_scores(ui, &mut st),
    }
}

/// Retire the previous library's requests and completion markers.
/// Outstanding catalogue writes retain their own per-library acknowledgements.
pub(super) fn stop_enrichment(ui: &MainWindow, st: &mut AppState) {
    match_review::stop(ui, st);
    imdb_search::stop(ui, st);
    stop_requests(ui, st);
}

/// Retire the requests that use keys which have changed since `before`. A search that asks no
/// service with them goes on, and so does an open Review Matches with its ticks: both compare
/// IMDb's public lists. Returns whether a search had to stop.
pub(super) fn retire_keys(ui: &MainWindow, st: &mut AppState, before: &AppConfig) -> bool {
    let stopped = imdb_search::retire_keys(ui, st, before);
    stop_requests(ui, st);
    stopped
}

fn stop_requests(ui: &MainWindow, st: &mut AppState) {
    st.metadata.cancel.store(true, Ordering::Relaxed);
    st.metadata.cancel = Arc::new(AtomicBool::new(false));
    set_imdb_check(ui, st, false);
    st.metadata.scores_asking = false;
    st.metadata.collections_asking = false;
    st.series.asked.clear();
    st.rematch.revisions.clear();
    st.rematch.search_generation += 1;
}
