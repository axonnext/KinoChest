//! Desktop IMDb searches use one cancellable job per library. Episode scores
//! and suggestions for movies and television share the same IMDb streams.
use super::{
    AppState, BrowseData, ImdbData, MainWindow, app, begin_dialog, end_dialog, in_background,
    match_review,
    metadata::refresh_imdb,
    refresh,
    saving::queue_record_save,
    scan::schedule_pending_rescan,
    set_status,
    transfer::{CatalogueTask, can_transfer, same_open_library},
};
use crate::Core::{
    imdb_data::{self, Progress, SearchResults, SearchScope, unsorted},
    models::{AppConfig, AxonCatalogRecord, AxonDirectoryCatalog},
    tmdb::TmdbToken,
};
use slint::ComponentHandle;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// The search of IMDb's files the user started, and what the last one learned.
#[derive(Default)]
pub(super) struct ImdbState {
    pub(super) running: Option<Arc<AtomicBool>>,
    /// Whether it also asks TMDB or OMDb, with the keys there were when it started.
    asks_tmdb: bool,
    asks_omdb: bool,
    /// Per-file explanations from the last completed manual rating check.
    /// These apply only to this open library and are never written to disk.
    pub(super) notes: imdb_data::RatingNotes,
}

#[cfg(test)]
impl ImdbState {
    /// A search that never ends by itself, for the tests of what else goes on meanwhile.
    pub(super) fn start_as_if(&mut self, cancel: Arc<AtomicBool>, omdb: bool, tmdb: bool) {
        self.running = Some(cancel);
        self.asks_omdb = omdb;
        self.asks_tmdb = tmdb;
    }
}

pub(super) fn register(ui: &MainWindow) {
    let weak = ui.as_weak();
    let imdb = ui.global::<ImdbData>();
    imdb.on_fix_unsorted(move || {
        if let Some(ui) = weak.upgrade() {
            prompt(&ui, SearchScope::Unsorted);
        }
    });
    let weak = ui.as_weak();
    imdb.on_find_missing_ratings(move || {
        if let Some(ui) = weak.upgrade() {
            prompt(&ui, SearchScope::Episodes);
        }
    });
    let weak = ui.as_weak();
    imdb.on_find_matches(move || {
        if let Some(ui) = weak.upgrade() {
            prompt(&ui, SearchScope::Unmatched);
        }
    });
    let weak = ui.as_weak();
    imdb.on_find_matches_and_ratings(move || {
        if let Some(ui) = weak.upgrade() {
            prompt(&ui, SearchScope::Both);
        }
    });
    let weak = ui.as_weak();
    imdb.on_cancel(move || {
        let Some(ui) = weak.upgrade() else { return };
        cancel(&ui);
    });
}

/// Cancel stops the search, or the check of the files selected in Review Matches.
fn cancel(ui: &MainWindow) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.imdb.running.is_some() {
        let sorting = ui.global::<ImdbData>().get_unsorted_active();
        stop(ui, &mut st);
        set_status(
            ui,
            if sorting {
                "Sorting cancelled. No genres or matches were changed."
            } else {
                "IMDb search cancelled. No matches or ratings were changed."
            },
        );
    } else if st.review.checking.is_some() {
        match_review::stop(ui, &mut st);
        set_status(ui, "Verification cancelled. No matches were changed.");
        drop(st);
        match_review::resume_settings(ui);
    }
}

pub(super) fn stop(ui: &MainWindow, st: &mut AppState) {
    let imdb = ui.global::<ImdbData>();
    if let Some(cancel) = st.imdb.running.take() {
        cancel.store(true, Ordering::Relaxed);
        imdb.set_episodes_active(false);
        imdb.set_combined_active(false);
        imdb.set_matches_active(false);
        imdb.set_unsorted_active(false);
        imdb.set_progress("".into());
        schedule_pending_rescan(ui, st);
    }
}

/// What is said when a search ends because of [`retire_keys`].
pub(super) const KEY_CHANGED: &str = "The IMDb search was cancelled because a key changed.";

/// Ends a running search if it asks a service with a key that has changed since `before`.
pub(super) fn retire_keys(ui: &MainWindow, st: &mut AppState, before: &AppConfig) -> bool {
    let changed = (st.imdb.asks_omdb && before.omdb_api_key != st.config.omdb_api_key)
        || (st.imdb.asks_tmdb && before.tmdb_read_access_token != st.config.tmdb_read_access_token);
    let stops = changed && st.imdb.running.is_some();
    if stops {
        stop(ui, st);
    }
    stops
}

pub(super) fn busy(st: &AppState) -> bool {
    st.imdb.running.is_some() || st.review.open.is_some() || st.review.checking.is_some()
}

pub(super) fn ready(st: &AppState, generation: u64) -> bool {
    can_transfer(st, generation, true) && !st.metadata.imdb_asking && !busy(st)
}

// Unmatched episode files require review. Only episodes with existing
// matches can receive ratings automatically during a combined search.
fn missing_rating(r: &AxonCatalogRecord) -> bool {
    r.missing_episode_rating() && r.has_match()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Plan {
    scope: SearchScope,
    movies: usize,
    genre_checks: usize,
    genre_tmdb_only: usize,
    missing_ids: usize,
    television: usize,
    ratings: usize,
    repairs: usize,
    ratings_needing_details: usize,
    manual_movies: usize,
    manual_episodes: usize,
}

// A record can lack a usable match yet still carry a manual choice or
// incomplete provider evidence. It stays visible, but is never overwritten.
pub(super) fn needs_fix(record: &AxonCatalogRecord) -> bool {
    !record.has_match() && !imdb_data::movies::eligible(record) && !imdb_data::tv::eligible(record)
}

pub(super) fn show_breakdown(ui: &MainWindow, catalog: &AxonDirectoryCatalog) {
    let plan = Plan::new(catalog, SearchScope::Unmatched);
    let browse = ui.global::<BrowseData>();
    browse.set_unmatched_summary(plan.summary().into());
    browse.set_unmatched_searchable(plan.unmatched() > 0);
}

/// The row label, action button and completion message must agree. A file
/// with a manual or conflicting match cannot be sent to Find Unmatched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RatingAction {
    Check,
    FindMatch,
    FixMatch,
}

pub(super) fn rating_action(row: &AxonCatalogRecord, recoverable: bool) -> Option<RatingAction> {
    if !row.missing_episode_rating() {
        return None;
    }
    Some(action_for_gap(row, recoverable))
}

fn action_for_gap(row: &AxonCatalogRecord, recoverable: bool) -> RatingAction {
    if row.has_match() && (recoverable || imdb_data::can_check_missing(row)) {
        RatingAction::Check
    } else if imdb_data::tv::eligible(row) {
        RatingAction::FindMatch
    } else {
        RatingAction::FixMatch
    }
}

#[derive(Default, Debug, Eq, PartialEq)]
pub(super) struct RatingGaps {
    pub(super) check: usize,
    pub(super) unmatched: usize,
    pub(super) fix: usize,
}

impl RatingGaps {
    fn count(catalog: &AxonDirectoryCatalog) -> Self {
        Self::with_hidden(catalog, &BTreeMap::new())
    }

    fn with_hidden(
        catalog: &AxonDirectoryCatalog,
        hidden: &BTreeMap<String, AxonCatalogRecord>,
    ) -> Self {
        let recovered = crate::Core::merge::rating_recoveries(catalog, hidden);
        let mut gaps = Self::default();
        imdb_data::visit_targets(
            catalog.entries.iter(),
            |key, row| {
                if row.missing_episode_rating() {
                    Some(action_for_gap(row, recovered.contains_key(key)))
                } else {
                    None
                }
            },
            |action| gaps.observe(action),
        );
        gaps
    }

    pub(super) fn observe(&mut self, action: Option<RatingAction>) {
        match action {
            Some(RatingAction::Check) => self.check += 1,
            Some(RatingAction::FindMatch) => self.unmatched += 1,
            Some(RatingAction::FixMatch) => self.fix += 1,
            None => {}
        }
    }

    fn total(&self) -> usize {
        self.check + self.fix + self.unmatched
    }

    fn summary(&self) -> String {
        [
            (self.check, "to check"),
            (self.fix, "for Fix Match"),
            (self.unmatched, "unmatched"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, label)| format!("{n} {label}"))
        .collect::<Vec<_>>()
        .join("  ·  ")
    }
}

pub(super) fn show_rating_breakdown(
    ui: &MainWindow,
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
) {
    let gaps = RatingGaps::with_hidden(catalog, hidden);
    let browse = ui.global::<BrowseData>();
    browse.set_rating_summary(gaps.summary().into());
    browse.set_ratings_searchable(gaps.check > 0);
    browse.set_ratings_matchable(gaps.unmatched > 0);
}

pub(super) fn media_counts(movies: usize, tv: usize) -> Vec<String> {
    let mut parts = Vec::new();
    if movies > 0 {
        parts.push(format!(
            "{movies} movie{}",
            if movies == 1 { "" } else { "s" }
        ));
    }
    if tv > 0 {
        parts.push(format!("{tv} TV episode{}", if tv == 1 { "" } else { "s" }));
    }
    parts
}

impl Plan {
    fn new(catalog: &AxonDirectoryCatalog, scope: SearchScope) -> Self {
        Self::with_hidden(catalog, scope, &BTreeMap::new())
    }

    fn with_hidden(
        catalog: &AxonDirectoryCatalog,
        scope: SearchScope,
        hidden: &BTreeMap<String, AxonCatalogRecord>,
    ) -> Self {
        Self::inspect(catalog, scope, hidden, |_, _| {})
    }

    fn inspect<'a>(
        catalog: &'a AxonDirectoryCatalog,
        scope: SearchScope,
        hidden: &BTreeMap<String, AxonCatalogRecord>,
        mut genre_target: impl FnMut(&'a String, &'a AxonCatalogRecord),
    ) -> Self {
        let mut plan = Self {
            scope,
            movies: 0,
            genre_checks: 0,
            genre_tmdb_only: 0,
            missing_ids: 0,
            television: 0,
            ratings: 0,
            repairs: 0,
            ratings_needing_details: 0,
            manual_movies: 0,
            manual_episodes: 0,
        };
        if scope == SearchScope::Unsorted {
            unsorted::visit_lookups(catalog, |key, row, request| {
                if let Some(request) = request {
                    plan.genre_checks += 1;
                    plan.genre_tmdb_only +=
                        usize::from(matches!(request, unsorted::GenreLookup::TmdbOnly));
                    genre_target(key, row);
                } else {
                    plan.missing_ids += 1;
                }
            });
            return plan;
        }
        let recovered = if scope.episodes() {
            crate::Core::merge::rating_recoveries(catalog, hidden)
        } else {
            BTreeMap::new()
        };
        enum Target {
            Movie,
            Television,
            ManualEpisode,
            ManualMovie,
            Repair,
            Rating,
            NeedsDetails,
        }
        imdb_data::visit_targets(
            catalog.entries.iter(),
            |key, record| {
                if scope.matches() && imdb_data::movies::eligible(record) {
                    Some(Target::Movie)
                } else if scope.matches() && imdb_data::tv::eligible(record) {
                    Some(Target::Television)
                } else if scope.matches() && !record.has_match() {
                    if record.episode_numbers().is_some() {
                        Some(Target::ManualEpisode)
                    } else {
                        Some(Target::ManualMovie)
                    }
                } else if scope.episodes() && missing_rating(record) {
                    // Use the same test as the lookup worker. A TVDb or TMDB
                    // match on its own does not identify the IMDb episode.
                    if recovered.contains_key(key) {
                        Some(Target::Repair)
                    } else if imdb_data::can_check_missing(record) {
                        Some(Target::Rating)
                    } else {
                        Some(Target::NeedsDetails)
                    }
                } else {
                    None
                }
            },
            |target| match target {
                Some(Target::Movie) => plan.movies += 1,
                Some(Target::Television) => plan.television += 1,
                Some(Target::ManualEpisode) => plan.manual_episodes += 1,
                Some(Target::ManualMovie) => plan.manual_movies += 1,
                Some(Target::Repair) => {
                    plan.repairs += 1;
                    plan.ratings += 1;
                }
                Some(Target::Rating) => plan.ratings += 1,
                Some(Target::NeedsDetails) => plan.ratings_needing_details += 1,
                None => {}
            },
        );
        plan
    }

    fn unmatched(self) -> usize {
        self.movies + self.television
    }

    fn manual(self) -> usize {
        self.manual_movies + self.manual_episodes
    }

    fn summary(self) -> String {
        let movies = self.movies + self.manual_movies;
        let tv = self.television + self.manual_episodes;
        let mut parts = media_counts(movies, tv);
        if self.manual() > 0 {
            parts.push(format!("{} for Fix Match", self.manual()));
        }
        parts.join("  ·  ")
    }

    fn manual_note(self) -> String {
        match self.manual() {
            0 => String::new(),
            1 => {
                "One unmatched file needs Fix Match. Open its movie or episode details to check it."
                    .into()
            }
            n => format!(
                "{n} unmatched files need Fix Match. Open their movie or episode details to check them."
            ),
        }
    }

    fn ratings_note(self) -> String {
        match self.ratings_needing_details {
            0 => String::new(),
            1 => {
                "One matched episode needs more IMDb details before its rating can be checked. Use Fix Match to check its identity.".into()
            }
            n => format!(
                "{n} matched episodes need more IMDb details before their ratings can be checked. Use Fix Match to check their identities."
            ),
        }
    }

    fn exclusions(self) -> String {
        [self.manual_note(), self.ratings_note()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn needs_tv(self) -> bool {
        self.television > 0 || self.ratings > 0
    }

    /// Recheck after the confirmation dialog, including all the series
    /// evidence that could have changed while it was open. Use that same
    /// selection to build the worker copy only if the plan still agrees.
    fn confirmed_snapshot(
        self,
        catalog: &AxonDirectoryCatalog,
        hidden: &BTreeMap<String, AxonCatalogRecord>,
    ) -> Option<AxonDirectoryCatalog> {
        let mut genres = Vec::new();
        let current = Self::inspect(catalog, self.scope, hidden, |key, row| {
            genres.push((key, row))
        });
        if current != self {
            return None;
        }
        let entries = if (self.needs_tv() && self.movies > 0)
            || (self.scope == SearchScope::Unsorted && genres.len() == catalog.entries.len())
        {
            // A mixed search needs all existing claims. When the whole
            // catalogue is needed, copy the tree directly in key order.
            catalog.entries.clone()
        } else if self.scope == SearchScope::Unsorted {
            genres
                .into_iter()
                .map(|(key, row)| (key.clone(), row.clone()))
                .collect()
        } else {
            catalog
                .entries
                .iter()
                .filter(|(_, row)| {
                    if row.episode_numbers().is_some() {
                        self.needs_tv()
                    } else {
                        self.movies > 0
                    }
                })
                .map(|(key, row)| (key.clone(), row.clone()))
                .collect()
        };
        Some(AxonDirectoryCatalog {
            library_root: catalog.library_root.clone(),
            entries,
            ..Default::default()
        })
    }

    #[cfg(test)]
    fn snapshot(self, catalog: &AxonDirectoryCatalog) -> AxonDirectoryCatalog {
        self.confirmed_snapshot(catalog, &BTreeMap::new()).unwrap()
    }

    fn description(self) -> String {
        if self.scope == SearchScope::Unsorted {
            let mut text = format!(
                "Look up missing genres in this library?\n\nMatched files to check — {}",
                self.genre_checks
            );
            if self.genre_tmdb_only > 0 {
                text.push_str(&format!(
                    "\nFiles that require a TMDB token — {}",
                    self.genre_tmdb_only
                ));
            }
            if self.missing_ids > 0 {
                text.push_str(&format!(
                    "\nSkipped because a saved ID is missing or inconsistent — {}",
                    self.missing_ids
                ));
            }
            text.push_str(
                "\n\nKinoChest uses saved movie and series IDs to fill in missing genres. Matches, ratings and genres you chose stay in place.",
            );
            text.push_str(
                "\n\nIf needed, KinoChest downloads the public IMDb title list (about 240 MB). Your filenames stay on this computer.\n\nUse Find Unmatched for unidentified files.",
            );
            return text;
        }
        let mut lines = Vec::new();
        if self.scope.matches() {
            lines.push(format!("Unmatched movies to search — {}", self.movies));
            lines.push(format!(
                "Unmatched TV episode files to search — {}",
                self.television
            ));
            if self.manual() > 0 {
                lines.push(self.manual_note());
            }
        }
        if self.ratings > 0 {
            lines.push(format!(
                "Matched episodes to check for a rating — {} across this library",
                self.ratings
            ));
        }
        if self.ratings_needing_details > 0 {
            lines.push(self.ratings_note());
        }
        if self.repairs > 0 {
            lines.push(format!(
                "Possible episode repairs — {}. KinoChest checks titles, episode numbers and series links before restoring a link, correcting a title or removing details that belong to another episode.",
                self.repairs
            ));
        }
        let estimate = if self.needs_tv() {
            "up to about 300 MB"
        } else {
            "about 240 MB"
        };
        lines.push(format!(
            "\nKinoChest will download {estimate} of public IMDb data. It checks titles on this computer. Your library and file paths stay here."
        ));
        if self.needs_tv() {
            lines.push("KinoChest removes any temporary IMDb lists when the check ends.".into());
        }
        if self.ratings > 0 {
            lines.push(
                "\nIf IMDb’s file has no score, KinoChest can check episode and series IDs using your OMDb key. Verified ratings are saved when the search finishes.".into(),
            );
        }
        if self.unmatched() > 0 {
            lines.push("You choose which matches to save in Review Matches.".into());
        }
        lines.push("\nYou can cancel while the search is running.".into());
        lines.join("\n")
    }
}

fn prompt(ui: &MainWindow, scope: SearchScope) {
    let rc = app();
    let st = rc.borrow();
    let generation = st.catalog_generation;
    if !ready(&st, generation) {
        set_status(
            ui,
            "Wait for the library and its current IMDb check to finish, then try again.",
        );
        return;
    }
    let plan = Plan::with_hidden(&st.catalog, scope, &st.hidden_extras);
    if scope == SearchScope::Unsorted {
        if plan.genre_checks == 0 {
            let mut note = if plan.missing_ids == 0 {
                String::from("No matched titles need a genre.")
            } else {
                String::from(
                    "The remaining matched titles lack a usable ID. Choose a genre on the info page.",
                )
            };
            if st.catalog.entries.values().any(|row| !row.has_match()) {
                note.push_str(" Use Find Unmatched for unidentified files.");
            }
            set_status(ui, note);
            return;
        }
        if st.config.tmdb_read_access_token.trim().is_empty()
            && plan.genre_tmdb_only == plan.genre_checks
        {
            set_status(
                ui,
                "These movies have only TMDB IDs. Add a TMDB token in Settings or choose a genre on the movie’s info page.",
            );
            return;
        }
    } else if plan.unmatched() == 0 && plan.ratings == 0 {
        if plan.manual() > 0 || plan.ratings_needing_details > 0 {
            set_status(ui, plan.exclusions());
            return;
        }
        set_status(
            ui,
            match scope {
                SearchScope::Both => {
                    "There are no unmatched files or missing ratings for matched episodes."
                }
                SearchScope::Unsorted => "No matched titles need a genre.",
                SearchScope::Unmatched => {
                    "There are no unmatched movies or TV episodes to look up in this library."
                }
                SearchScope::Episodes
                    if st
                        .catalog
                        .entries
                        .values()
                        .any(|row| row.missing_episode_rating() && !row.has_match()) =>
                {
                    "The remaining episodes need a match first. Choose Find Unmatched or open an episode and choose Fix Match."
                }
                SearchScope::Episodes => {
                    "There are no missing ratings for matched episodes in this library."
                }
            },
        );
        return;
    }
    drop(st);
    if !begin_dialog(ui) {
        return;
    }
    let dialog = rfd::AsyncMessageDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title(match scope {
            SearchScope::Unmatched => "Find Unmatched",
            SearchScope::Unsorted => "Fix Unsorted",
            SearchScope::Episodes => "Find Missing Episode Ratings",
            SearchScope::Both => "Find Matches and Ratings",
        })
        .set_buttons(rfd::MessageButtons::OkCancel)
        .set_description(plan.description());
    let weak = ui.as_weak();
    if slint::spawn_local(async move {
        let answer = dialog.show().await;
        end_dialog();
        if answer == rfd::MessageDialogResult::Ok
            && let Some(ui) = weak.upgrade()
        {
            start(&ui, generation, plan);
        }
    })
    .is_err()
    {
        end_dialog();
        set_status(ui, "Could not open the IMDb search confirmation.");
    }
}

fn progress_text(p: Progress) -> String {
    if p.stage == imdb_data::OMDB_EPISODES {
        return format!("{}…", p.stage);
    }
    let mb = |bytes| bytes as f64 / 1_000_000.0;
    match p.total {
        Some(total) if total >= p.received => format!(
            "IMDb · {} — {:.1} of {:.1} MB",
            p.stage,
            mb(p.received),
            mb(total)
        ),
        _ if p.received > 0 => format!("IMDb · {} — {:.1} MB received", p.stage, mb(p.received)),
        _ => format!("IMDb · {} — connecting…", p.stage),
    }
}

fn start(ui: &MainWindow, generation: u64, plan: Plan) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let Some(snapshot) = ready(&st, generation)
        .then(|| plan.confirmed_snapshot(&st.catalog, &st.hidden_extras))
        .flatten()
    else {
        set_status(ui, "The library changed or is busy. Please try again.");
        return;
    };
    // Excluded extras can veto a TV match, but never become search targets.
    let hidden = if plan.needs_tv() {
        st.hidden_extras
            .iter()
            .filter(|(_, r)| r.episode_numbers().is_some())
            .map(|(key, row)| (key.clone(), row.clone()))
            .collect()
    } else {
        BTreeMap::new()
    };
    let catalog_path = st.catalog_path.clone();
    let asks_tmdb = plan.genre_checks > 0;
    let asks_omdb = asks_tmdb || plan.ratings > 0;
    let providers = asks_omdb.then(|| {
        (
            TmdbToken::new(if asks_tmdb {
                &st.config.tmdb_read_access_token
            } else {
                ""
            }),
            st.config.omdb_api_key.clone(),
        )
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let token = cancel.clone();
    let weak = ui.as_weak();
    if in_background(ui, crate::Core::background::Kind::Interactive, move || {
        let running = token.clone();
        let result = imdb_data::search(
            &snapshot,
            &hidden,
            plan.scope,
            providers,
            &token,
            catalog_path,
            move |p| {
                let weak = weak.clone();
                let running = running.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if !running.load(Ordering::Relaxed)
                        && let Some(ui) = weak.upgrade()
                    {
                        ui.global::<ImdbData>()
                            .set_progress(progress_text(p).into());
                    }
                });
            },
        );
        move |ui| {
            if !token.load(Ordering::Relaxed) {
                finish(ui, generation, plan, result);
            }
        }
    }) {
        st.imdb.running = Some(cancel);
        st.imdb.asks_tmdb = asks_tmdb;
        st.imdb.asks_omdb = asks_omdb;
        let imdb = ui.global::<ImdbData>();
        imdb.set_matches_active(plan.scope == SearchScope::Unmatched);
        imdb.set_episodes_active(plan.scope == SearchScope::Episodes);
        imdb.set_combined_active(plan.scope == SearchScope::Both);
        let sorting = plan.scope == SearchScope::Unsorted;
        imdb.set_unsorted_active(sorting);
        imdb.set_progress(
            if sorting {
                "Checking missing genres…"
            } else {
                "Preparing IMDb search…"
            }
            .into(),
        );
    }
}

// An export reads its own snapshot. A pending player launch can only mark
// watched, which the per-record merge preserves. Keep the stricter guards
// for starting searches, accepting review choices and changing files.
fn compatible_with_results(task: Option<CatalogueTask>, rematching: bool) -> bool {
    !rematching && matches!(task, None | Some(CatalogueTask::Export))
}

fn finish(ui: &MainWindow, generation: u64, plan: Plan, result: Result<SearchResults, String>) {
    let rc = app();
    let mut st = rc.borrow_mut();
    stop(ui, &mut st);
    if st.saving.close_when_saved
        || !same_open_library(&st, generation)
        || !compatible_with_results(st.catalogue_task, !st.rematch.revisions.is_empty())
        || st.metadata.imdb_asking
        || busy(&st)
    {
        set_status(
            ui,
            "The library changed or is busy. No search results were applied. Please try again.",
        );
        return;
    }
    let found = match result {
        Ok(found) => found,
        Err(why) => {
            let action = if plan.scope == SearchScope::Unsorted {
                "check missing genres"
            } else {
                "complete the IMDb search"
            };
            set_status(ui, format!("Could not {action}. {why}"));
            return;
        }
    };
    if let Some(ratings) = found.ratings {
        st.metadata.ratings = Some(ratings);
    }
    let mut note = plan.exclusions();
    if plan.scope == SearchScope::Unsorted {
        let mut warnings = Vec::new();
        if found.sorting.service_failed {
            warnings.push("A configured service could not finish the lookup.");
        }
        if found.sorting.titles_failed {
            warnings.push("The IMDb title download failed. Try Fix Unsorted again.");
        }
        if found.sorting.conflicts > 0 {
            warnings.push("Conflicting IDs were left unchanged.");
        }
        let changed = found.sorting.apply(&mut st.catalog);
        if !changed.is_empty() {
            let keys = changed.iter().map(String::as_str).collect::<Vec<_>>();
            queue_record_save(ui, &mut st, &keys);
            refresh(ui, &mut st);
        }
        let remaining = unsorted::remaining(&st.catalog);
        note = match changed.len() {
            0 => "No genres added.".to_owned(),
            1 => "Added a genre to 1 matched file.".to_owned(),
            n => format!("Added genres to {n} matched files."),
        };
        if remaining > 0 {
            note.push_str(&format!(" Still missing a genre — {remaining}."));
            if warnings.is_empty() {
                note.push_str(" Choose a genre on the info page.");
            } else {
                note.push(' ');
                note.push_str(&warnings.join(" "));
            }
        }
        set_status(ui, note);
        return;
    }
    if plan.ratings > 0 {
        let AppState {
            catalog,
            hidden_extras,
            ..
        } = &mut *st;
        let changed = imdb_data::apply_missing_with_hidden(catalog, hidden_extras, &found.episodes);
        if !changed.is_empty() {
            let keys = changed.iter().map(String::as_str).collect::<Vec<_>>();
            queue_record_save(ui, &mut st, &keys);
        }
        // A successful search may explain every remaining gap without
        // changing a single score. Cancelled and failed searches keep the
        // last complete result for this library.
        st.imdb.notes = found.episodes.notes().clone();
        refresh(ui, &mut st);
        let remaining = RatingGaps::with_hidden(&st.catalog, &st.hidden_extras);
        if !note.is_empty() {
            note.push(' ');
        }
        note.push_str(&rating_result(changed.len(), &remaining));
    }
    // A read-only series or details page can stay behind Review Matches.
    // Never lose a verified rating just because a different dialog blocks review.
    if plan.unmatched() > 0 && can_present_review(ui.get_dialog_layer(), st.dialog_open) {
        match_review::present(
            ui,
            &mut st,
            generation,
            plan.unmatched(),
            found.movies,
            found.television,
            &note,
        );
    } else {
        if plan.unmatched() > 0 {
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(
                "Close the open dialog and run Find Unmatched… to review possible matches.",
            );
        }
        set_status(ui, note);
        refresh_imdb(ui, &mut st);
    }
}

fn can_present_review(layer: i32, external_dialog: bool) -> bool {
    !external_dialog && matches!(layer, 0..=2)
}

pub(super) fn scan_rating_note(catalog: &AxonDirectoryCatalog) -> Option<String> {
    let gaps = RatingGaps::count(catalog);
    let subject = match gaps.total() {
        0 => return None,
        1 => "One episode has no IMDb rating".to_string(),
        n => format!("{n} episodes have no IMDb rating"),
    };
    Some(format!(
        "{subject}. Open Missing Ratings to see the files and what to check next."
    ))
}

fn rating_result(added: usize, remaining: &RatingGaps) -> String {
    let noun = if added == 1 { "rating" } else { "ratings" };
    let mut note = format!(
        "{added} episode {noun} added. {} still missing in this library.",
        remaining.total()
    );
    if remaining.total() > 0 {
        note.push_str(" See Missing Ratings.");
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        models::SortMode,
        omdb::FileFacts,
        shelf,
        shelf::{Scope, totals::compute_library_stats},
    };
    use crate::MainWindow::bindings::{LibraryData, SeriesData};
    use crate::MainWindow::offscreen::offscreen_window;
    use crate::ViewModels::{
        browse::rows::build_catalog_view,
        series::page::{build_series_panel, build_series_panel_with_hidden},
    };
    use slint::{ModelRc, VecModel};
    use std::{path::Path, rc::Rc};
    #[test]
    fn a_read_only_export_can_coexist_with_results_but_edits_must_finish_first() {
        use CatalogueTask::*;
        for task in [None, Some(Import), Some(Export), Some(Recycle)] {
            assert!(!compatible_with_results(task, true));
            assert_eq!(
                compatible_with_results(task, false),
                matches!(task, None | Some(Export))
            );
        }
    }

    #[test]
    fn review_can_open_over_browsing_pages_but_never_over_an_editor_or_picker() {
        for layer in 0..=9 {
            assert_eq!(can_present_review(layer, false), layer <= 2);
            assert!(!can_present_review(layer, true));
        }
    }

    #[test]
    fn progress_reports_only_measured_bytes_when_length_is_unknown() {
        for total in [None, Some(1)] {
            let text = progress_text(Progress {
                stage: "Titles",
                received: 2_500_000,
                total,
            });
            assert!(text.contains("2.5 MB received"));
            assert!(!text.contains(" of "));
        }
        assert!(
            progress_text(Progress {
                stage: "Ratings",
                received: 1_200_000,
                total: Some(3_000_000)
            })
            .contains("1.2 of 3.0 MB")
        );
    }
    fn file(key: &str, episode: Option<u32>) -> AxonCatalogRecord {
        let parsed = crate::Core::parser::ParsedMediaFilename {
            title: "A Northern Crossing".into(),
            year: Some("2018".into()),
            episode,
            season: episode.map(|_| 1),
            ..Default::default()
        };
        crate::Core::omdb::unmatched_record(
            &parsed,
            FileFacts::new(Path::new(key), Default::default()),
            0,
        )
    }

    #[test]
    fn large_search_plans_keep_unmatched_and_manual_files_out_of_ratings() {
        let _ = crate::Core::resources::worker_limit();
        let mut catalog = AxonDirectoryCatalog::default();
        let mut manual = file("manual.mkv", Some(2));
        manual.set_manual_match(true);
        let mut matched = file("matched.mkv", Some(3));
        assert!(matched.set_episode_imdb_id("tt9800015671"));
        let rows = [
            file("film.mkv", None),
            file("local.mkv", Some(1)),
            manual,
            matched,
        ];
        for n in 0..700 {
            for (i, row) in rows.iter().enumerate() {
                catalog.entries.insert(format!("{n}/{i}.mkv"), row.clone());
            }
        }
        let plan = Plan::new(&catalog, SearchScope::Both);
        assert_eq!(
            (plan.movies, plan.television, plan.manual_episodes),
            (700, 700, 700)
        );
        assert_eq!((plan.ratings, plan.ratings_needing_details), (700, 0));
        let gaps = RatingGaps::count(&catalog);
        assert_eq!((gaps.check, gaps.fix, gaps.unmatched), (700, 700, 700));
    }

    #[test]
    fn missing_ratings_separates_unmatched_files_from_checkable_and_incomplete_matches() {
        let mut catalog = AxonDirectoryCatalog::default();
        let mut checkable = file("one.mkv", Some(1));
        assert!(checkable.set_episode_imdb_id("tt9800015671"));
        checkable.set_series_imdb_rating("8.5");
        let mut incomplete = file("two.mkv", Some(2));
        if let AxonCatalogRecord::TvSeriesEpisode { series_tmdb_id, .. } = &mut incomplete {
            *series_tmdb_id = "42".into();
        }
        let mut rated = file("four.mkv", Some(4));
        rated.set_title_imdb_rating("7.5");
        catalog.entries.extend([
            ("one.mkv".into(), checkable),
            ("two.mkv".into(), incomplete),
            ("three.mkv".into(), file("three.mkv", Some(3))),
            ("four.mkv".into(), rated),
            ("movie.mkv".into(), file("movie.mkv", None)),
        ]);
        catalog.reindex_series();
        assert_eq!(compute_library_stats(&catalog).missing_rating_count, 3);
        let gaps = RatingGaps::count(&catalog);
        assert_eq!(
            gaps.summary(),
            "1 to check  ·  1 for Fix Match  ·  1 unmatched"
        );
        assert_eq!(gaps.check, 1);
        let view = build_catalog_view(&catalog, "", &Scope::MissingRatings, SortMode::TitleAsc);
        assert_eq!(view.shown, 3);
        assert!(
            view.rows[view.index["two.mkv"]]
                .detail
                .starts_with("Use Fix Match")
        );
        assert!(
            view.rows[view.index["three.mkv"]]
                .detail
                .starts_with("Unmatched")
        );
        catalog
            .entries
            .get_mut("one.mkv")
            .unwrap()
            .set_title_imdb_rating("9.1");
        let gaps = RatingGaps::count(&catalog);
        assert_eq!(gaps.summary(), "1 for Fix Match  ·  1 unmatched");
        assert_eq!(gaps.check, 0);
    }

    #[test]
    fn a_manual_unmatched_episode_cannot_be_offered_to_find_unmatched() {
        let mut catalog = AxonDirectoryCatalog::default();
        let mut manual = file("one.mkv", Some(1));
        manual.set_manual_match(true);
        catalog.entries.insert("one.mkv".into(), manual);
        catalog.reindex_series();
        let group = catalog
            .series_links
            .key(&catalog.entries["one.mkv"])
            .unwrap();
        let panel = build_series_panel(&catalog, &group, "", |_| None).unwrap();
        assert!(panel.state.missing_episode_ratings);
        assert!(!panel.state.ratings_searchable && !panel.state.ratings_matchable);
        assert!(panel.rows[0].detail.starts_with("Use Fix Match"));
        let list = build_catalog_view(&catalog, "", &Scope::MissingRatings, SortMode::TitleAsc);
        assert_eq!(
            panel.rows[0].detail,
            list.rows[list.index["one.mkv"]].detail
        );
        assert_eq!(RatingGaps::count(&catalog).summary(), "1 for Fix Match");
        let plan = Plan::new(&catalog, SearchScope::Both);
        assert_eq!(
            (plan.ratings, plan.television, plan.manual_episodes),
            (0, 0, 1)
        );
    }

    #[test]
    fn a_season_offers_the_search_that_can_help_its_missing_episodes() {
        let mut catalog = AxonDirectoryCatalog::default();
        catalog
            .entries
            .insert("one.mkv".into(), file("one.mkv", Some(1)));
        let mut second = file("two.mkv", Some(2));
        if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut second {
            *season_number = Some(2);
        }
        assert!(second.set_episode_imdb_id("tt9800015671"));
        catalog.entries.insert("two.mkv".into(), second);
        catalog.reindex_series();
        let group = catalog
            .series_links
            .key(&catalog.entries["one.mkv"])
            .unwrap();
        let season = |tab: &str| build_series_panel(&catalog, &group, tab, |_| None).unwrap();
        let first = season("Season 1");
        let next = season("Season 2");
        assert_eq!(
            (
                first.state.ratings_searchable,
                first.state.ratings_matchable
            ),
            (false, true)
        );
        assert_eq!(
            (next.state.ratings_searchable, next.state.ratings_matchable),
            (true, false)
        );
        assert!(first.rows[0].detail.starts_with("Unmatched"));
        assert_eq!(next.rows[0].detail.as_str(), "two.mkv");
        assert_eq!(
            RatingGaps::count(&catalog).summary(),
            "1 to check  ·  1 unmatched"
        );
    }

    #[test]
    fn clicks_and_keys_on_a_mixed_season_can_match_check_and_cancel() {
        use slint::platform::{
            Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        };
        use std::{cell::Cell, rc::Rc};

        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = MainWindow::new().unwrap();
        ui.global::<LibraryData>().set_opened(true);
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(960, 720));

        let mut catalog = AxonDirectoryCatalog::default();
        let mut matched = file("one.mkv", Some(1));
        assert!(matched.set_episode_imdb_id("tt9800015671"));
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut matched {
            *episode_name =
                "This title is longer than the available space in a narrow season panel".into();
        }
        let notes = imdb_data::RatingNotes::for_test("one.mkv", &matched, "No score in IMDb data");
        catalog.entries.insert("one.mkv".into(), matched);
        catalog
            .entries
            .insert("two.mkv".into(), file("two.mkv", Some(2)));
        catalog.reindex_series();
        let group = catalog
            .series_links
            .key(&catalog.entries["one.mkv"])
            .unwrap();
        let panel =
            build_series_panel_with_hidden(&catalog, &BTreeMap::new(), &notes, &group, "", |_| {
                None
            })
            .unwrap();
        assert!(panel.state.ratings_searchable && panel.state.ratings_matchable);
        let row = &panel.rows[panel.index["one.mkv"]];
        assert_eq!(row.episode_position.as_str(), "S01E01");
        assert_eq!(row.rating_note.as_str(), "No score in IMDb data");
        let series = ui.global::<SeriesData>();
        series.set_state(panel.state);
        series.set_rows(ModelRc::new(VecModel::from(panel.rows)));
        let action = Rc::new(Cell::new(""));
        let called = action.clone();
        series.on_tab_chosen(move |_| called.set("tab"));
        let called = action.clone();
        series.on_season_watched(move || called.set("watched"));
        let called = action.clone();
        let imdb = ui.global::<ImdbData>();
        imdb.on_find_missing_ratings(move || called.set("ratings"));
        let called = action.clone();
        imdb.on_find_matches(move || called.set("unmatched"));
        let called = action.clone();
        imdb.on_cancel(move || called.set("cancel"));
        let settle = || {
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![slint::Rgb8Pixel::default(); 960 * 720];
                renderer.render(&mut pixels, 960);
            });
        };
        let press = |key: Key| {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            slint::platform::update_timers_and_animations();
        };
        let click = |x, y| {
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            ui.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            ui.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
            settle();
        };
        settle();
        click(330., 145.);
        assert_eq!(action.take(), "tab");
        press(Key::Tab);
        press(Key::Space);
        assert_eq!(action.take(), "watched");
        press(Key::Tab);
        press(Key::Return);
        assert_eq!(action.take(), "ratings");
        click(828., 145.);
        assert_eq!(action.take(), "watched");
        click(715., 184.);
        assert_eq!(action.take(), "ratings");
        imdb.set_combined_active(true);
        imdb.set_progress("Reading IMDb data".into());
        settle();
        click(864., 184.);
        assert_eq!(action.take(), "cancel");
        imdb.set_combined_active(false);
        settle();
        click(864., 184.);
        assert_eq!(action.take(), "unmatched");
        ui.hide().unwrap();
    }

    #[test]
    fn manual_files_stay_in_unmatched_without_inflating_the_search_count() {
        let mut catalog = AxonDirectoryCatalog::default();
        let mut film = file("incomplete.mkv", None);
        if let AxonCatalogRecord::Movie { imdb_url, .. } = &mut film {
            *imdb_url = "https://www.imdb.com/title/broken/".into();
        }
        catalog.entries.insert("incomplete.mkv".into(), film);
        catalog
            .entries
            .insert("zero.mkv".into(), file("zero.mkv", Some(0)));
        catalog.reindex_series();
        let plan = Plan::new(&catalog, SearchScope::Unmatched);
        assert_eq!(plan.unmatched(), 0);
        assert_eq!(
            plan.manual(),
            compute_library_stats(&catalog).unmatched_count
        );
        assert_eq!(
            plan.summary(),
            "1 movie  ·  1 TV episode  ·  2 for Fix Match"
        );
        assert!(plan.manual_note().contains("Fix Match"));
        assert!(catalog.entries.values().all(needs_fix));
        let list = build_catalog_view(&catalog, "", &Scope::Unmatched, SortMode::TitleAsc);
        assert_eq!(list.shown, 2);
        assert!(
            list.rows
                .iter()
                .any(|r| r.detail.starts_with("Use Fix Match"))
        );

        catalog
            .entries
            .insert("new.mkv".into(), file("new.mkv", None));
        let mixed = Plan::new(&catalog, SearchScope::Both);
        assert_eq!((mixed.movies, mixed.television, mixed.ratings), (1, 0, 0));
        assert_eq!(mixed.unmatched() + mixed.manual(), 3);
        assert!(
            mixed
                .description()
                .contains("2 unmatched files need Fix Match")
        );
        assert!(mixed.description().contains("240 MB"));
        let scores = Plan::new(&catalog, SearchScope::Episodes);
        assert_eq!(scores.manual(), 0);
        assert!(scores.manual_note().is_empty());
    }

    #[test]
    fn unmatched_opens_the_season_that_needs_attention_even_for_manual_matches() {
        let mut matched = file("pilot.mkv", Some(1));
        assert!(matched.set_episode_imdb_id("tt9800015671"));
        let mut later = file("later.mkv", Some(4));
        if let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            manual_match,
            ..
        } = &mut later
        {
            *season_number = Some(3);
            *manual_match = true;
        }
        let mut catalog = AxonDirectoryCatalog::default();
        catalog.entries.insert("pilot.mkv".into(), matched);
        catalog.entries.insert("later.mkv".into(), later);
        catalog.reindex_series();
        let group = catalog
            .series_links
            .key(&catalog.entries["later.mkv"])
            .unwrap();
        let scope = Scope::Unmatched;
        let list = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
        assert_eq!(list.shown, 1);
        assert!(list.rows[1].detail.starts_with("S03E04"));
        assert_eq!(
            shelf::landing::series_landing(&catalog, &group, &scope, ""),
            ("Season 3".into(), Some("later.mkv".into()))
        );
        assert_eq!(
            shelf::landing::series_action_target(&catalog, &group, &scope, ""),
            Ok(Some("later.mkv"))
        );
        assert_eq!(
            shelf::next_to_watch(&catalog, "", &scope)[0].video_key(),
            "later.mkv"
        );
        assert!(
            catalog
                .entries
                .get_mut("later.mkv")
                .unwrap()
                .set_episode_imdb_id("tt9800015672")
        );
        assert!(shelf::landing::series_action_target(&catalog, &group, &scope, "").is_err());
    }

    #[test]
    fn unmatched_series_distinguishes_episode_files_from_series_totals() {
        let mut known = file("one.mkv", Some(1));
        assert!(known.set_episode_imdb_id("tt9800015671"));
        let mut pending = file("two.mkv", Some(2));
        let mut catalog = AxonDirectoryCatalog::default();
        catalog.entries.insert("one.mkv".into(), known);
        catalog.entries.insert("two.mkv".into(), pending.clone());
        catalog.reindex_series();
        let plan = Plan::new(&catalog, SearchScope::Unmatched);
        assert_eq!(plan.summary(), "1 TV episode");
        assert!(plan.manual_note().is_empty());
        let list = build_catalog_view(&catalog, "", &Scope::Unmatched, SortMode::TitleAsc);
        assert_eq!(list.shown, 1);
        assert!(
            list.rows
                .iter()
                .any(|row| row.detail == "S01E02  ·  2 episodes · 1 unmatched")
        );
        if let AxonCatalogRecord::TvSeriesEpisode { manual_match, .. } = &mut pending {
            *manual_match = true;
        }
        catalog.entries.insert("two.mkv".into(), pending);
        let revised = Plan::new(&catalog, SearchScope::Unmatched);
        assert_ne!(plan, revised);
        assert_eq!((revised.unmatched(), revised.manual()), (0, 1));
        assert!(revised.manual_note().starts_with("One unmatched file"));
    }

    #[test]
    fn unmatched_search_includes_tv_only_libraries_and_keeps_existing_claims() {
        let mut catalog = AxonDirectoryCatalog::default();
        let mut known = file("one.mkv", Some(1));
        assert!(known.set_episode_imdb_id("tt9800015671"));
        known.set_title_imdb_rating("7.4");
        catalog.entries.insert("one.mkv".into(), known);
        catalog
            .entries
            .insert("two.mkv".into(), file("two.mkv", Some(2)));
        let plan = Plan::new(&catalog, SearchScope::Unmatched);
        assert_eq!((plan.movies, plan.television, plan.ratings), (0, 1, 0));
        assert_eq!(plan.snapshot(&catalog).entries, catalog.entries);
        let confirmation = plan.description();
        assert!(confirmation.contains("TV episode files to search — 1"));
        assert!(confirmation.contains("300 MB") && confirmation.contains("Review Matches"));
        assert!(!confirmation.contains("are saved"));
        assert!(!confirmation.contains("OMDb"));
        let ratings = Plan::new(&catalog, SearchScope::Episodes);
        assert_eq!((ratings.unmatched(), ratings.ratings), (0, 0));
    }

    #[test]
    fn a_provider_match_without_imdb_evidence_does_not_trigger_a_download() {
        let mut catalog = AxonDirectoryCatalog::default();
        let mut known = file("one.mkv", Some(1));
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            manual_match,
            ..
        } = &mut known
        {
            *series_tvdb_id = "3101".into();
            *manual_match = true;
        }
        assert!(known.has_match());
        catalog.entries.insert("one.mkv".into(), known.clone());
        for scope in [SearchScope::Both, SearchScope::Episodes] {
            let plan = Plan::new(&catalog, scope);
            assert_eq!(
                (plan.unmatched(), plan.ratings, plan.ratings_needing_details),
                (0, 0, 1)
            );
            assert!(!plan.needs_tv());
            assert!(plan.exclusions().contains("Fix Match"));
        }
        catalog
            .entries
            .insert("film.mkv".into(), file("film.mkv", None));
        let movies = Plan::new(&catalog, SearchScope::Both);
        assert!(movies.description().contains("240 MB"));
        assert!(!movies.description().contains("are saved"));
        assert_eq!(movies.snapshot(&catalog).entries.len(), 1);
        assert!(known.set_episode_imdb_id("tt9800015671"));
        catalog.entries.insert("one.mkv".into(), known);
        let mixed = Plan::new(&catalog, SearchScope::Both);
        assert_eq!(
            (
                mixed.unmatched(),
                mixed.ratings,
                mixed.ratings_needing_details
            ),
            (1, 1, 0)
        );
        assert!(mixed.exclusions().is_empty() && mixed.needs_tv());
        assert!(mixed.description().contains("300 MB"));
    }

    #[test]
    fn an_uncheckable_rating_is_distinct_from_an_unmatched_file() {
        let mut catalog = AxonDirectoryCatalog::default();
        for number in 1..=2 {
            let mut record = file("matched.mkv", Some(number));
            if let AxonCatalogRecord::TvSeriesEpisode { series_tmdb_id, .. } = &mut record {
                *series_tmdb_id = "9012".into();
            }
            catalog
                .entries
                .insert(format!("matched-{number}.mkv"), record);
        }
        let mut unknown = file("unknown.mkv", Some(3));
        if let AxonCatalogRecord::TvSeriesEpisode { manual_match, .. } = &mut unknown {
            *manual_match = true;
        }
        catalog.entries.insert("unknown.mkv".into(), unknown);
        let plan = Plan::new(&catalog, SearchScope::Both);
        assert_eq!((plan.manual(), plan.ratings_needing_details), (1, 2));
        assert!(plan.exclusions().contains("One unmatched file"));
        assert!(plan.exclusions().contains("2 matched episodes"));
        assert!(
            Plan::new(&catalog, SearchScope::Unmatched)
                .ratings_note()
                .is_empty()
        );
        let gaps = RatingGaps::count(&catalog);
        assert_eq!(gaps.summary(), "3 for Fix Match");
        assert_eq!(
            gaps.total(),
            compute_library_stats(&catalog).missing_rating_count
        );
        assert_eq!(
            rating_result(1, &gaps),
            "1 episode rating added. 3 still missing in this library. See Missing Ratings."
        );
        assert!(rating_result(0, &gaps).contains("0 episode ratings added"));
    }

    #[test]
    fn combined_search_counts_only_matched_episodes_for_automatic_ratings() {
        let mut catalog = AxonDirectoryCatalog::default();
        let mut known = file("one.mkv", Some(1));
        assert!(known.set_episode_imdb_id("tt9800015671"));
        catalog.entries.insert("one.mkv".into(), known);
        catalog
            .entries
            .insert("two.mkv".into(), file("two.mkv", Some(2)));
        catalog
            .entries
            .insert("film.mkv".into(), file("film.mkv", None));
        let plan = Plan::new(&catalog, SearchScope::Both);
        assert_eq!((plan.movies, plan.television, plan.ratings), (1, 1, 1));
        assert_eq!(plan.unmatched(), 2);
        assert_eq!(plan.snapshot(&catalog).entries, catalog.entries);
        let text = plan.description();
        assert!(
            text.contains("Unmatched movies to search — 1")
                && text.contains("TV episode files to search — 1")
        );
        assert!(
            text.contains("rating — 1")
                && text.contains("You choose")
                && text.contains("are saved")
        );
        let ratings = Plan::new(&catalog, SearchScope::Episodes);
        assert_eq!((ratings.unmatched(), ratings.ratings), (0, 1));
        assert_eq!(ratings.snapshot(&catalog).entries.len(), 2);
        assert!(!ratings.description().contains("Review Matches"));
        assert!(ratings.description().contains("across this library"));
        assert!(text.contains("OMDb") && ratings.description().contains("OMDb"));
        assert!(
            scan_rating_note(&catalog)
                .unwrap()
                .starts_with("2 episodes have no IMDb rating")
        );
        catalog
            .entries
            .get_mut("one.mkv")
            .unwrap()
            .set_title_imdb_rating("7.3");
        // The unmatched episode is still on the same checklist, even
        // though the rating search has finished its last eligible file.
        let remaining = RatingGaps::count(&catalog);
        assert_eq!(remaining.summary(), "1 unmatched");
        assert!(rating_result(1, &remaining).contains("1 still missing"));
        assert!(
            scan_rating_note(&catalog)
                .unwrap()
                .starts_with("One episode")
        );
        catalog.entries.remove("two.mkv");
        assert_eq!(scan_rating_note(&catalog), None);
    }

    #[test]
    fn movie_only_plan_omits_tv_data_and_detects_tv_changes_before_start() {
        let mut catalog = AxonDirectoryCatalog::default();
        catalog
            .entries
            .insert("film.mkv".into(), file("film.mkv", None));
        let plan = Plan::new(&catalog, SearchScope::Unmatched);
        assert_eq!((plan.movies, plan.television), (1, 0));
        assert!(plan.description().contains("240 MB"));
        catalog
            .entries
            .insert("show.mkv".into(), file("show.mkv", Some(2)));
        assert_ne!(Plan::new(&catalog, SearchScope::Unmatched), plan);
    }

    #[test]
    fn fix_unsorted_ignores_unmatched_files_and_independent_shelf_choices() {
        let mut catalog = AxonDirectoryCatalog::default();
        catalog
            .entries
            .insert("movie".into(), file("new.mkv", None));
        catalog
            .entries
            .insert("tv".into(), file("show.mkv", Some(1)));
        let mut pinned = file("choice.mkv", None);
        pinned.set_shelf_genre("Drama".into());
        catalog.entries.insert("choice".into(), pinned);
        let mut saved = file("saved.mkv", None);
        if let AxonCatalogRecord::Movie { imdb_id, .. } = &mut saved {
            *imdb_id = "tt0000001".into();
        }
        catalog.entries.insert("known".into(), saved);
        let plan = Plan::new(&catalog, SearchScope::Unsorted);
        assert_eq!(
            (
                plan.unmatched(),
                plan.genre_checks,
                plan.ratings,
                plan.missing_ids
            ),
            (0, 1, 0, 0)
        );
        assert!(!plan.needs_tv() && !plan.description().contains("Review Matches"));
        assert_eq!(
            plan.snapshot(&catalog).entries.keys().collect::<Vec<_>>(),
            ["known"]
        );
        let matching = Plan::new(&catalog, SearchScope::Unmatched);
        assert_eq!((matching.movies, matching.television), (2, 1));
        assert_eq!(matching.genre_checks, 0);
        catalog.entries.remove("movie");
        assert_eq!(plan, Plan::new(&catalog, SearchScope::Unsorted));
        catalog.entries.remove("known");
        assert_eq!(Plan::new(&catalog, SearchScope::Unsorted).genre_checks, 0);
    }

    #[test]
    fn mixed_genre_confirmation_rechecks_how_many_files_require_tmdb() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, imdb, tmdb) in [
            ("Crossing.mkv", "tt9876001", "42"),
            ("Hills.mkv", "tt9876002", "43"),
            ("Bay.mkv", "", "44"),
        ] {
            let mut movie = file(key, None);
            if let AxonCatalogRecord::Movie {
                imdb_id, tmdb_id, ..
            } = &mut movie
            {
                *imdb_id = imdb.into();
                *tmdb_id = tmdb.into();
            }
            catalog.entries.insert(key.into(), movie);
        }
        let plan = Plan::new(&catalog, SearchScope::Unsorted);
        assert_eq!((plan.genre_checks, plan.genre_tmdb_only), (3, 1));
        assert!(plan.description().contains("require a TMDB token — 1"));
        if let Some(AxonCatalogRecord::Movie { imdb_id, .. }) = catalog.entries.get_mut("Hills.mkv")
        {
            imdb_id.clear();
        }
        let next = Plan::new(&catalog, SearchScope::Unsorted);
        assert_eq!((next.genre_checks, next.genre_tmdb_only), (3, 2));
        assert!(
            plan.confirmed_snapshot(&catalog, &BTreeMap::new())
                .is_none()
        );
        assert_eq!(next.snapshot(&catalog).entries.len(), 3);
    }

    #[test]
    fn genre_confirmation_detects_a_change_to_tmdb_only_even_with_identical_counts() {
        let mut catalog = AxonDirectoryCatalog::default();
        let key = "Crossing.mkv";
        let mut movie = file(key, None);
        if let AxonCatalogRecord::Movie {
            imdb_id, tmdb_id, ..
        } = &mut movie
        {
            *imdb_id = "tt9876001".into();
            *tmdb_id = "42".into();
        }
        catalog.entries.insert(key.into(), movie);
        let plan = Plan::new(&catalog, SearchScope::Unsorted);
        assert!(plan.genre_tmdb_only < plan.genre_checks);
        assert_eq!(plan.genre_checks, 1);
        let row = catalog.entries.get_mut(key).unwrap();
        if let AxonCatalogRecord::Movie { imdb_id, .. } = row {
            imdb_id.clear();
        }
        let revised = Plan::new(&catalog, SearchScope::Unsorted);
        assert_eq!(revised.genre_checks, plan.genre_checks);
        assert_eq!(revised.genre_tmdb_only, revised.genre_checks);
        assert!(
            plan.confirmed_snapshot(&catalog, &BTreeMap::new())
                .is_none()
        );
        catalog.entries.get_mut(key).unwrap().set_watched(true);
        let snapshot = revised.snapshot(&catalog);
        assert!(snapshot.entries[key].is_watched());
        catalog
            .entries
            .get_mut(key)
            .unwrap()
            .set_shelf_genre("Drama".into());
        assert!(
            revised
                .confirmed_snapshot(&catalog, &BTreeMap::new())
                .is_none()
        );
    }

    #[test]
    fn genre_snapshot_keeps_only_eligible_movies_in_order_across_windows() {
        crate::Core::resources::worker_limit();
        let mut catalog = AxonDirectoryCatalog::default();
        let sample = file("Sample.mkv", None);
        let mut wanted = Vec::new();
        let mut inconsistent = 0;
        for i in 0..crate::Core::parallel::ROW_BATCH + 73 {
            let key = format!("Film {i:05}.mkv");
            let mut record = sample.clone();
            if let AxonCatalogRecord::Movie {
                imdb_id,
                imdb_url,
                tmdb_id,
                ..
            } = &mut record
            {
                match i % 5 {
                    0 => {
                        *imdb_id = "tt9876001".into();
                        wanted.push(key.clone());
                    }
                    1 => {
                        *tmdb_id = "42".into();
                        wanted.push(key.clone());
                    }
                    2 => {
                        *tmdb_id = "42".into();
                        *imdb_id = "tt9876001".into();
                        *imdb_url = "https://www.imdb.com/title/tt9876002/".into();
                        inconsistent += 1;
                    }
                    3 => {
                        *imdb_id = "tt9876001".into();
                        record.set_shelf_genre("Drama".into());
                    }
                    _ => {}
                }
            }
            catalog.entries.insert(key, record);
        }
        let plan = Plan::new(&catalog, SearchScope::Unsorted);
        assert!(plan.genre_tmdb_only < plan.genre_checks);
        assert_eq!(plan.genre_checks, wanted.len());
        assert_eq!(plan.missing_ids, inconsistent);
        assert_eq!(unsorted::remaining(&catalog), wanted.len() + inconsistent);
        let snapshot = plan.snapshot(&catalog);
        assert!(snapshot.entries.keys().eq(wanted.iter()));
    }

    #[test]
    fn fix_unsorted_button_starts_and_cancels_in_both_views_and_respects_busy_state() {
        use slint::platform::{PointerEventButton, WindowEvent};
        use std::cell::Cell;
        let window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        ui.global::<LibraryData>().set_opened(true);
        let browse = ui.global::<BrowseData>();
        browse.set_total(1);
        browse.set_title("Movies › Unsorted".into());
        browse.set_tab(1);
        browse.set_genre("Unsorted".into());
        browse.set_shown(1);
        let action = Rc::new(Cell::new(""));
        let started = action.clone();
        let imdb_page = ui.global::<ImdbData>();
        imdb_page.on_fix_unsorted(move || started.set("start"));
        let cancelled = action.clone();
        imdb_page.on_cancel(move || cancelled.set("cancel"));
        ui.show().unwrap();
        const WIDTH: usize = 960;
        const HEIGHT: usize = 720;
        window.set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
        let render = || {
            slint::platform::update_timers_and_animations();
            let mut pixels = vec![slint::Rgb8Pixel::default(); WIDTH * HEIGHT];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut pixels, WIDTH);
            });
            pixels
        };
        for shelf in [true, false] {
            browse.set_shelf_view(shelf);
            browse.set_unsorted_movies_view(false);
            let before = render();
            browse.set_unsorted_movies_view(true);
            let after = render();
            // Locate the newly drawn button on the right of the heading.
            let x = WIDTH - 60;
            let changed: Vec<usize> = (0..200)
                .filter(|&y| before[y * WIDTH + x] != after[y * WIDTH + x])
                .collect();
            assert!(changed.len() > 15, "missing action in heading {changed:?}");
            let y = changed[changed.len() / 2];
            let click = || {
                render();
                let position = slint::LogicalPosition::new(x as f32, y as f32);
                let button = PointerEventButton::Left;
                ui.window()
                    .dispatch_event(WindowEvent::PointerMoved { position });
                ui.window()
                    .dispatch_event(WindowEvent::PointerPressed { position, button });
                ui.window()
                    .dispatch_event(WindowEvent::PointerReleased { position, button });
                action.take()
            };
            assert_eq!(click(), "start");
            imdb_page.set_checking(true);
            assert_eq!(click(), "");
            imdb_page.set_checking(false);
            imdb_page.set_unsorted_active(true);
            assert_eq!(click(), "cancel");
            imdb_page.set_unsorted_active(false);
            browse.set_searching(true);
            assert_eq!(click(), "");
            browse.set_searching(false);
        }
        ui.hide().unwrap();
    }
}
