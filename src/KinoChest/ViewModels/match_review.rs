//! Local, opt-in review. Search and file verification both run off the UI thread.
//! The selection model contains only display values. All proposed data and IDs
//! come from the corresponding immutable suggestion in the application state.
use super::{
    APP, AppState, BrowseData, ImdbData, LibraryData, MainWindow, MovieSuggestion, ReviewData, app,
    details::refresh_after_matches,
    imdb_search, in_background,
    menus::open_link,
    metadata::{MetadataRefresh, refresh_metadata, stop_enrichment},
    rematch::dated_parts,
    saving::{keep_open_after_skips, save_record_edits},
    scan::schedule_pending_rescan,
    selection::ViewSelection,
    set_status,
    settings::use_settings,
    transfer::{CatalogueTask, library_ready},
};
use crate::Core::{
    imdb_data::{
        self,
        movies::{self, Evidence},
        tv,
    },
    models::{self, AxonCatalogRecord, AxonDirectoryCatalog},
    omdb, parallel,
    rematch::review::{Proposal, VerifiedSelection, install_matches, validated, verify_selection},
    shelf::{self, TvSearch},
    unix_now,
};
use slint::ModelExt;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// The suggestions under review, and the check of those approved.
#[derive(Default)]
pub(super) struct ReviewState {
    pub(super) open: Option<Review>,
    /// The user has approved selected suggestions. Their files are being verified.
    pub(super) checking: Option<Arc<AtomicBool>>,
}

impl Proposal {
    /// The suggestion as a row of the review page.
    fn row(&self) -> MovieSuggestion {
        let (title, detail, reason) = match self {
            Self::Movie(s) => {
                let reason = match s.evidence {
                    Evidence::TitleYear => "Title and year".to_owned(),
                    Evidence::UniqueTitle => "Unique title · verify the year".to_owned(),
                    Evidence::Position(n) => format!("Release order · verify film {n}"),
                    Evidence::Miniseries => "Miniseries · overall rating".to_owned(),
                    Evidence::Alternative => "Possible match · choose one for this file".to_owned(),
                };
                (s.title(), s.detail(), format!("Movies · {reason}"))
            }
            Self::Television(s) => (
                s.title(),
                s.detail(),
                format!("Television · {}", s.reason()),
            ),
        };
        let (show_title, show_years, episode_title) = match self {
            Self::Television(s) => s.review_titles(),
            Self::Movie(_) => ("", "", ""),
        };
        MovieSuggestion {
            source_index: 0,
            show_title: show_title.into(),
            show_years: show_years.into(),
            episode_title: episode_title.into(),
            file: self.key().into(),
            title: title.into(),
            detail: detail.into(),
            reason: reason.into(),
            television: matches!(self, Self::Television(_)),
            alternative: self.is_alternative(),
            selected: false,
        }
    }
}

pub(super) struct Review {
    generation: u64,
    proposals: Vec<Proposal>,
}

impl Review {
    fn new(
        generation: u64,
        catalog: &AxonDirectoryCatalog,
        hidden: &BTreeMap<String, AxonCatalogRecord>,
        mut movies: Vec<movies::Suggestion>,
        mut television: Vec<tv::Suggestion>,
    ) -> Self {
        // The user can watch a video or choose a shelf while IMDb data is
        // downloading. Carry only those two choices into the review snapshot.
        // All other changes still have to pass the original evidence checks,
        // and after display even these choices are frozen for approval.
        let prepare = |key: &str, before: &mut AxonCatalogRecord| {
            if let Some(live) = catalog.entries.get(key) {
                before.set_watched(live.is_watched());
                if before.shelf_genre() != live.shelf_genre() {
                    before.set_shelf_genre(live.shelf_genre().to_owned());
                }
            }
        };
        parallel::for_each_mut(&mut movies, 128, |movie| {
            prepare(&movie.key, &mut movie.before);
        });
        parallel::for_each_mut(&mut television, 64, |episode| {
            episode.prepare_series_details(catalog);
            episode.prepare_review_sources(prepare);
        });
        // Sort the proposals themselves so the selection, IMDb link and
        // saved record all follow the same order, even with mixed filenames.
        parallel::sort_by(&mut television, |a, b| {
            a.review_order().cmp(&b.review_order())
        });
        let proposals = movies
            .into_iter()
            .map(Proposal::Movie)
            .chain(television.into_iter().map(Proposal::Television));
        let proposals = validated(catalog, hidden, proposals, unix_now())
            .into_iter()
            .map(|(proposal, _)| proposal)
            .collect();
        Self {
            generation,
            proposals,
        }
    }

    fn selected(self, rows: &ModelRc<MovieSuggestion>) -> Vec<Proposal> {
        if rows.row_count() != self.proposals.len() {
            return Vec::new();
        }
        // Read Slint's live model only on this thread. Check plain values
        // against the original proposals in bounded batches. One mismatch
        // rejects the whole action, including earlier batches.
        let mut picked = Vec::new();
        let mut files = HashSet::new();
        let mut selected = Vec::new();
        let valid = |batch: &[(usize, usize, MovieSuggestion)], chosen: &[Proposal]| {
            parallel::all_limit(batch, batch.len() / 64, |part| {
                part.iter().all(|(index, offset, row)| {
                    let mut expected = chosen[*offset].row();
                    expected.source_index = *index as i32;
                    expected.selected = true;
                    *row == expected
                })
            })
        };
        for (i, proposal) in self.proposals.into_iter().enumerate() {
            let Some(row) = rows.row_data(i) else {
                return Vec::new();
            };
            if !row.selected {
                continue;
            }
            // A file can have multiple candidates with the same title and
            // year. Never resolve a stale or duplicate approval by order.
            if row.source_index != i as i32 || !files.insert(row.file.clone()) {
                return Vec::new();
            }
            selected.push((i, picked.len(), row));
            picked.push(proposal);
            if selected.len() == 512 {
                if !valid(&selected, &picked) {
                    return Vec::new();
                }
                selected.clear();
            }
        }
        if !valid(&selected, &picked) {
            return Vec::new();
        }
        picked
    }
}

// Slint renders a filtered view of one full selection model. A row keeps its
// original index even if a preceding row disappears from the Selected view.
fn install_rows(ui: &MainWindow, mut rows: Vec<MovieSuggestion>) {
    let mut tv = 0;
    for (index, row) in rows.iter_mut().enumerate() {
        row.source_index = index as i32;
        row.selected = false;
        tv += i32::from(row.television);
    }
    let review = ui.global::<ReviewData>();
    review.set_tv_count(tv);
    review.set_movie_count(rows.len() as i32 - tv);
    review.set_undo_rows(ModelRc::default());
    review.set_selected_count(0);
    review.set_selected_tv(0);
    review.set_selection_summary("".into());
    review.set_suggestions(ModelRc::new(VecModel::from(rows)));
    filter_review(ui, 0, "");
}

// Only a complete title and its own date identify a production. Never
// admit a different proposal through a stale folder or an ID in its details.
fn production_label(name: &str, start: &str, end: Option<&str>) -> String {
    match end {
        Some(last) => format!("{name} ({start} - {last})"),
        None => format!("{name} ({start})"),
    }
}

fn production_key(text: &str) -> String {
    let folded = shelf::title_search_key(text.trim());
    if let Some((name, start, end)) = dated_parts(&folded) {
        return production_label(name, start, end);
    }
    folded
}

enum ReviewSearch {
    Imdb(String),
    File(Option<SharedString>),
    Filename(String),
    DatedTitle {
        label: String,
        literal: String,
    },
    Text {
        folded: String,
        title_text: String,
        tv: TvSearch,
    },
}

fn same_filename(file: &str, folded: &str) -> bool {
    let name = file.rsplit_once('/').map_or(file, |(_, name)| name);
    shelf::matches_search_key(name, folded)
}

impl ReviewSearch {
    fn library_video<K: AsRef<str> + Copy + Sync>(
        query: &str,
        root: &str,
        files: impl IntoIterator<Item = K>,
    ) -> Self {
        if models::is_video_path_query(query) {
            return Self::File(
                models::pasted_file(query, root, files).map(|file| file.as_ref().into()),
            );
        }
        let folded = shelf::search_key(query);
        // An exact filename can belong to an already matched file. Keep
        // longer names out of Select Shown even when that file has no row.
        // Check the first few names directly. For a large library, share
        // the remaining comparisons and stop after the first matching batch.
        if TvSearch::new(&folded) == TvSearch::NumberedFilename
            || parallel::any(files.into_iter(), 256, |file| {
                same_filename(file.as_ref(), &folded)
            })
        {
            return Self::Filename(folded);
        }
        Self::text(folded)
    }

    fn new(query: &str, root: &str, source: &ModelRc<MovieSuggestion>) -> Self {
        let query = query.trim();
        let query = query
            .strip_prefix('"')
            .and_then(|q| q.strip_suffix('"'))
            .filter(|q| !q.trim().is_empty())
            .unwrap_or(query);
        let lower = query.to_ascii_lowercase();
        if imdb_data::valid_title_id(&lower) {
            return Self::Imdb(lower);
        }
        if lower.contains("imdb.com/")
            && let Some(id) = omdb::normalize_imdb_id(query)
        {
            return Self::Imdb(id);
        }
        if models::video_search_name(query) {
            return APP.with(|cell| {
                if let Some(app) = cell.get() {
                    let Ok(st) = app.try_borrow() else {
                        return Self::File(None);
                    };
                    return Self::library_video(
                        query,
                        root,
                        st.catalog
                            .entries
                            .keys()
                            .chain(st.hidden_extras.keys())
                            .chain(st.missing_videos.keys()),
                    );
                }
                let files = source.iter().map(|row| row.file).collect::<HashSet<_>>();
                Self::library_video(query, root, &files)
            });
        }
        Self::text(shelf::search_key(&query.trim().replace('\\', "/")))
    }

    fn text(folded: String) -> Self {
        let title_text = shelf::title_search_key(&folded);
        if let Some((name, start, end)) = dated_parts(&title_text) {
            return Self::DatedTitle {
                label: production_label(name, start, end),
                literal: title_text,
            };
        }
        let tv = TvSearch::new(&folded);
        Self::Text {
            title_text,
            folded,
            tv,
        }
    }

    fn matches(&self, row: &MovieSuggestion) -> bool {
        match self {
            // Match only the proposed IMDb identities. The old filename can
            // contain a different ID, and one title ID can prefix another.
            Self::Imdb(id) => row
                .detail
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word.eq_ignore_ascii_case(id)),
            Self::File(key) => key.as_ref() == Some(&row.file),
            Self::Filename(name) => same_filename(&row.file, name),
            Self::DatedTitle { label, literal } => {
                if !row.television {
                    return production_key(&row.title) == *label;
                }
                shelf::title_search_key(&row.episode_title) == *literal
                    || shelf::title_search_key(&row.show_title) == *literal
                    || production_key(&models::movie_display_title(
                        &row.show_title,
                        &row.show_years,
                    )) == *label
                    || shelf::names_series_start(label, &row.show_title, &row.show_years)
            }
            Self::Text {
                folded,
                title_text,
                tv,
            } => {
                let title_contains =
                    |field: &str| shelf::title_search_key(field).contains(title_text.as_str());
                let contains = |field: &str| shelf::search_key(field).contains(folded.as_str());
                if !row.television {
                    if *tv == TvSearch::NumericTitle {
                        let title = row.title.trim();
                        let (name, year, _) = dated_parts(title).unwrap_or((title, "", None));
                        return year == folded || title_contains(name);
                    }
                    return title_contains(&row.title)
                        || contains(&row.file)
                        || contains(&row.detail);
                }
                // Never fall back to a bare code in a filename, a generated caption,
                // an IMDb identifier or a score. A title like “24” remains searchable.
                match tv {
                    TvSearch::Position | TvSearch::NumberedFilename => return false,
                    TvSearch::NumericTitle => {
                        return [&row.show_title, &row.episode_title]
                            .into_iter()
                            .any(|name| shelf::search_key(name.trim()) == *folded);
                    }
                    TvSearch::Text => {}
                }
                title_contains(&row.show_title)
                    || title_contains(&row.episode_title)
                    || contains(&row.file)
                    || (folded.contains('(')
                        && title_contains(&format!("{} ({})", row.show_title, row.show_years)))
                    || (folded.starts_with("tt") && contains(&row.detail))
            }
        }
    }
}

fn in_view(row: &MovieSuggestion, view: i32) -> bool {
    match view {
        1 => !row.television,
        2 => row.television,
        3 => row.selected,
        _ => true,
    }
}

// Normalising thousands of titles on each keystroke can dominate a search.
// Read the model on its owning thread. Only plain row values reach helpers.
// An unindexed model, small list or cheap identity check uses the live
// predicate directly. The mask is valid for initial construction only.
fn initial_matches(
    source: &ModelRc<MovieSuggestion>,
    view: i32,
    query: &ReviewSearch,
) -> Option<(Rc<Vec<bool>>, i32)> {
    const GRAIN: usize = 256;
    if source.row_count() < 2 * GRAIN
        || matches!(query, ReviewSearch::File(_) | ReviewSearch::Imdb(_))
        || !source.as_any().is::<VecModel<MovieSuggestion>>()
        || crate::Core::resources::local_limit() < 2
    {
        return None;
    }
    let mut matches = Vec::with_capacity(source.row_count());
    let mut shown = 0;
    let mut rows = source.iter();
    while matches.len() < source.row_count() {
        let batch: Vec<_> = rows.by_ref().take(parallel::ROW_BATCH).collect();
        if batch.is_empty() {
            return None;
        }
        let limit = batch.len() / GRAIN;
        let hits = parallel::map_limit(&batch, limit, |row| {
            in_view(row, view) && query.matches(row)
        });
        for (row, hit) in batch.iter().zip(hits) {
            if row.source_index != matches.len() as i32 {
                return None;
            }
            shown += i32::from(hit && row.selected);
            matches.push(hit);
        }
    }
    Some((Rc::new(matches), shown))
}

fn filtered_rows(
    source: ModelRc<MovieSuggestion>,
    view: i32,
    query: &str,
    selected: i32,
    root: &str,
) -> (ModelRc<MovieSuggestion>, i32) {
    if view == 0 && query.trim().is_empty() {
        return (source, 0);
    }
    let search = (!query.trim().is_empty()).then(|| ReviewSearch::new(query, root, &source));
    let initial = search
        .as_ref()
        .and_then(|q| initial_matches(&source, view, q));
    // The live filter also runs on later changes, including ticks in the
    // Selected view. Never let it reuse a stale result after construction.
    let mask = initial.as_ref().map(|(hits, _)| Rc::downgrade(hits));
    let visible = ModelRc::new(source.filter(move |row| {
        if let Some(hits) = mask.as_ref().and_then(|m| m.upgrade())
            && let Some(hit) = hits.get(row.source_index as usize)
        {
            return *hit;
        }
        in_view(row, view) && search.as_ref().is_none_or(|q| q.matches(row))
    }));
    // Selecting another candidate for a file rebuilds this view and its hidden count.
    let shown = if selected == 0 {
        0
    } else if let Some((_, shown)) = initial {
        shown
    } else {
        visible.iter().filter(|row| row.selected).count() as i32
    };
    (visible, (selected - shown).max(0))
}

fn filter_review(ui: &MainWindow, view: i32, query: &str) {
    let root = ui
        .global::<LibraryData>()
        .get_libraries()
        .iter()
        .find(|library| library.is_active)
        .map(|library| library.path)
        .unwrap_or_default();
    let review = ui.global::<ReviewData>();
    let (rows, hidden) = filtered_rows(
        review.get_suggestions(),
        view,
        query,
        review.get_selected_count(),
        &root,
    );
    review.set_filter(view);
    if review.get_query().as_str() != query {
        review.set_query(query.into());
    }
    review.set_hidden_count(hidden);
    review.set_bulk_available(rows.iter().any(|row| !row.alternative && !row.selected));
    review.set_rows(rows);
}

// Build a new model before changing any ticks. In the Selected view each
// cleared row disappears immediately, so mutating it while iterating would
// skip every other file. Validate the projection against the source as well.
fn revise_shown(
    source: &ModelRc<MovieSuggestion>,
    shown: &ModelRc<MovieSuggestion>,
    select: bool,
) -> Option<ModelRc<MovieSuggestion>> {
    if shown.row_count() == 0 {
        return None;
    }
    let mut rows: Vec<_> = source.iter().collect();
    let mut changed = false;
    for display in shown.iter() {
        let row = rows.get_mut(usize::try_from(display.source_index).ok()?)?;
        if *row != display {
            return None;
        }
        // Clearing explicitly selected alternatives is safe. Selecting them
        // requires an individual click even if filtering shows just one.
        if select && row.alternative {
            continue;
        }
        changed |= row.selected != select;
        row.selected = select;
    }
    changed.then(|| ModelRc::new(VecModel::from(rows)))
}

fn selection_summary(ui: &MainWindow, total: i32, tv: i32) {
    let review = ui.global::<ReviewData>();
    review.set_selected_count(total);
    review.set_selected_tv(tv);
    review.set_selection_summary(
        imdb_search::media_counts((total - tv) as usize, tv as usize)
            .join("  ·  ")
            .into(),
    );
}

fn replace_selection(
    ui: &MainWindow,
    next: ModelRc<MovieSuggestion>,
    previous: ModelRc<MovieSuggestion>,
) {
    let (mut total, mut tv) = (0, 0);
    for row in next.iter().filter(|r| r.selected) {
        total += 1;
        tv += i32::from(row.television);
    }
    let review = ui.global::<ReviewData>();
    review.set_undo_rows(previous);
    review.set_suggestions(next);
    selection_summary(ui, total, tv);
    filter_review(
        ui,
        ui.global::<ReviewData>().get_filter(),
        &ui.global::<ReviewData>().get_query(),
    );
}

pub(super) fn register(ui: &MainWindow) {
    let weak = ui.as_weak();
    let review = ui.global::<ReviewData>();
    review.on_select_rows(move |select| {
        if let Some(ui) = weak.upgrade() {
            let review_page = ui.global::<ReviewData>();
            let source = review_page.get_suggestions();
            if let Some(next) = revise_shown(&source, &review_page.get_rows(), select) {
                replace_selection(&ui, next, source);
            }
        }
    });
    let weak = ui.as_weak();
    review.on_undo(move || {
        if let Some(ui) = weak.upgrade()
            && ui.global::<ReviewData>().get_can_undo()
        {
            replace_selection(
                &ui,
                ui.global::<ReviewData>().get_undo_rows(),
                ModelRc::default(),
            );
        }
    });
    let weak = ui.as_weak();
    review.on_filter_rows(move |view, query| {
        if let Some(ui) = weak.upgrade() {
            filter_review(&ui, view, &query);
        }
    });
    let weak = ui.as_weak();
    review.on_dismiss(move || {
        if let Some(ui) = weak.upgrade() {
            stop(&ui, &mut app().borrow_mut());
            set_status(&ui, "Review cancelled. No matches were changed.");
        }
    });
    let weak = ui.as_weak();
    review.on_toggle(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        toggle(&ui, index);
    });
    let weak = ui.as_weak();
    review.on_open_title(move |index| {
        let page = app()
            .borrow()
            .review
            .open
            .as_ref()
            .and_then(|r| r.proposals.get(index as usize))
            .map(Proposal::page);
        if let (Some(ui), Some(page)) = (weak.upgrade(), page) {
            open_link(&ui, &page);
        }
    });
    let weak = ui.as_weak();
    review.on_apply(move || {
        if let Some(ui) = weak.upgrade() {
            apply(&ui);
        }
    });
}

/// Ticks or clears one suggestion. Of the alternatives for a file, only one can be ticked.
fn toggle(ui: &MainWindow, index: i32) {
    let review = ui.global::<ReviewData>();
    let rows = review.get_suggestions();
    let Some(mut row) = rows.row_data(index as usize) else {
        return;
    };
    if row.source_index != index {
        return;
    }
    if row.alternative {
        // Work on the full model so a hidden choice for this file
        // cannot remain selected. Recalculate counts and the current
        // projection together, preserving the user's search term.
        let mut next: Vec<_> = rows.iter().collect();
        for (i, candidate) in next.iter_mut().enumerate() {
            if candidate.file == row.file {
                candidate.selected = i == index as usize && !row.selected;
            }
        }
        replace_selection(ui, ModelRc::new(VecModel::from(next)), ModelRc::default());
        return;
    }
    row.selected = !row.selected;
    let delta = if row.selected { 1 } else { -1 };
    let total = review.get_selected_count() + delta;
    let tv = review.get_selected_tv() + if row.television { delta } else { 0 };
    review.set_undo_rows(ModelRc::default());
    rows.set_row_data(index as usize, row);
    selection_summary(ui, total, tv);
    review.set_bulk_available(
        review
            .get_rows()
            .iter()
            .any(|r| !r.alternative && !r.selected),
    );
}

pub(super) fn stop(ui: &MainWindow, st: &mut AppState) {
    let review = ui.global::<ReviewData>();
    let imdb = ui.global::<ImdbData>();
    if let Some(cancel) = st.review.checking.take() {
        cancel.store(true, Ordering::Relaxed);
        review.set_checking(false);
        imdb.set_matches_active(false);
        imdb.set_progress("".into());
    }
    st.review.open = None;
    review.set_shown(false);
    install_rows(ui, Vec::new());
    schedule_pending_rescan(ui, st);
}

pub(super) fn resume_settings(ui: &MainWindow) {
    let deferred = app().borrow_mut().settings.deferred.take();
    if let Some((config, notice, announce)) = deferred {
        use_settings(ui, config, notice, announce);
    }
}

fn review_summary(rows: &[MovieSuggestion], total: usize, prefix: &str) -> String {
    let files = rows
        .iter()
        .map(|r| r.file.as_str())
        .collect::<HashSet<_>>()
        .len();
    let noun = if total == 1 { "file" } else { "files" };
    let guidance = if rows.iter().any(|r| r.alternative) {
        "Choose one match per file or leave it unticked. Select Shown skips possible matches."
    } else {
        "Select only the matches you recognise."
    };
    format!("{prefix}Suggested matches for {files} of {total} {noun}. {guidance}")
}

pub(super) fn present(
    ui: &MainWindow,
    st: &mut AppState,
    generation: u64,
    total: usize,
    movies: Vec<movies::Suggestion>,
    television: Vec<tv::Suggestion>,
    episode_note: &str,
) {
    let prefix = if episode_note.is_empty() {
        String::new()
    } else {
        format!("{episode_note} ")
    };
    let review = Review::new(
        generation,
        &st.catalog,
        &st.hidden_extras,
        movies,
        television,
    );
    if review.proposals.is_empty() {
        set_status(
            ui,
            format!("{prefix}No matches available for review. Use Fix Match to search by title."),
        );
        return;
    }
    let rows = parallel::map(&review.proposals, Proposal::row);
    let review_page = ui.global::<ReviewData>();
    review_page.set_summary(review_summary(&rows, total, &prefix).into());
    install_rows(ui, rows);
    st.review.open = Some(review);
    review_page.set_shown(true);
}

// A search can finish while a read-only export or a player's launch is
// still running. Keep the review model, filter and selections through a
// temporary conflict. The normal approval and file checks still run on retry.
fn take_for_apply(
    ui: &MainWindow,
    review: &mut Option<Review>,
    task: Option<CatalogueTask>,
    launching: bool,
) -> Option<Review> {
    review.as_ref()?;
    if task == Some(CatalogueTask::Export) || launching {
        let wait = if task == Some(CatalogueTask::Export) {
            "Wait for the catalogue export to finish"
        } else {
            "Wait for the video player to open"
        };
        // Keep the review totals and any rating results visible. The
        // completion message replaces this notice when the task finishes.
        set_status(
            ui,
            format!("{wait}, then click Apply Selected again. Your selections are unchanged."),
        );
        return None;
    }
    review.take()
}

fn apply(ui: &MainWindow) {
    let review_page = ui.global::<ReviewData>();
    if review_page.get_hidden_count() > 0 {
        filter_review(ui, 3, "");
        return;
    }
    let rc = app();
    let mut st = rc.borrow_mut();
    let task = st.catalogue_task;
    let launching = !st.pending_plays.active.is_empty();
    let Some(review) = take_for_apply(ui, &mut st.review.open, task, launching) else {
        return;
    };
    let generation = review.generation;
    let expected = review_page.get_selected_count();
    let selected = review.selected(&review_page.get_suggestions());
    stop(ui, &mut st);
    if selected.len() as i32 != expected {
        set_status(
            ui,
            "The selected matches changed. No matches were applied. Run the search again.",
        );
        return;
    }
    if selected.is_empty() {
        return;
    }
    if !imdb_search::ready(&st, generation) {
        set_status(ui, "The library changed. No matches were applied.");
        return;
    }
    let root = st.catalog_folder.clone().expect("a loaded library");
    let drive = st.catalog.root_identity.clone();
    let count = selected.len();
    let token = Arc::new(AtomicBool::new(false));
    let cancel = token.clone();
    if in_background(ui, crate::Core::background::Kind::Interactive, move || {
        let checked = verify_selection(&root, &drive, selected, &cancel);
        move |ui| {
            if !cancel.load(Ordering::Relaxed) {
                commit(ui, generation, count, checked);
                resume_settings(ui);
            }
        }
    }) {
        st.review.checking = Some(token);
        ui.global::<ReviewData>().set_checking(true);
        let imdb = ui.global::<ImdbData>();
        imdb.set_matches_active(true);
        imdb.set_progress("Checking selected files before saving their matches…".into());
    }
}

fn commit(
    ui: &MainWindow,
    generation: u64,
    count: usize,
    result: Result<VerifiedSelection, String>,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    stop(ui, &mut st);
    // A close request waits for this edit. Do not let it invalidate the
    // approval itself. If any selection failed, keep the result visible.
    if !library_ready(&st, generation, true) || st.metadata.imdb_asking || imdb_search::busy(&st) {
        keep_open_after_skips(ui, &mut st, count, 0);
        set_status(ui, "The library changed. No matches were applied.");
        return;
    }
    let checked = match result {
        Ok(items) => items,
        Err(err) => {
            keep_open_after_skips(ui, &mut st, count, 0);
            set_status(ui, format!("Could not verify the library. {err}"));
            return;
        }
    };
    // Validate the entire batch before touching it. Approving one file must
    // not invalidate another proposal with the same supporting evidence.
    let approved = checked.approved(&st.catalog, &st.hidden_extras, unix_now());
    let selection = ViewSelection::open(ui, &st);
    let state = &mut *st;
    let mut edits = install_matches(&mut state.catalog, &state.hidden_extras, approved);
    if !edits.keys.is_empty() {
        stop_enrichment(ui, &mut st);
        st.catalog_generation += 1;
        save_record_edits(ui, &mut st, &mut edits, false);
        refresh_after_matches(ui, &mut st, selection);
        refresh_metadata(ui, &mut st, MetadataRefresh::ApprovedMatches);
    }
    let changed = edits.keys.len();
    keep_open_after_skips(ui, &mut st, count, changed);
    // A deferred folder scan reports its own result just after this one.
    // Keep the verified counts there too, without repeating an unmatched
    // total that the scan itself might change.
    if st.scan.again && st.scan.watch_generation.is_some() {
        st.notices.push(verified_counts(changed, count - changed));
    }
    set_status(
        ui,
        result_message(
            changed,
            count - changed,
            ui.global::<BrowseData>().get_unmatched_count() as usize,
        ),
    );
}

fn verified_counts(applied: usize, skipped: usize) -> String {
    let result = match applied {
        0 => "No matches applied.".to_owned(),
        1 => "Applied 1 match.".to_owned(),
        n => format!("Applied {n} matches."),
    };
    if skipped == 0 {
        result
    } else {
        format!("{result} Skipped {skipped} due to changes, conflicts or unavailable files.")
    }
}

fn result_message(applied: usize, skipped: usize, remaining: usize) -> String {
    let result = verified_counts(applied, skipped);
    let rest = match remaining {
        0 => "No unmatched files left.".to_owned(),
        1 => "1 file still unmatched.".to_owned(),
        n => format!("{n} files still unmatched."),
    };
    format!("{result} {rest}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        merge,
        models::SortMode,
        omdb::FileFacts,
        parser,
        rematch::{
            self,
            review::{
                tests::{mixed_fixture, write_review_fixture},
                verify,
            },
        },
        resources,
        scanner::compute_fingerprint,
        shelf::Scope,
    };
    use crate::MainWindow::bindings::{CoversData, DetailsData, SeriesData};
    use crate::MainWindow::offscreen::offscreen_window;
    use crate::ViewModels::{
        browse::rows::build_catalog_view, details::page::build_details_state,
        series::page::build_series_panel, session::Session, with_notices,
    };

    #[test]
    fn a_changed_key_leaves_an_open_review_and_its_ticks() {
        let session = Session::start("key-review");
        let ui = &session.ui;
        let mut theirs = {
            let rc = app();
            let mut st = rc.borrow_mut();
            let review = Review::new(
                st.catalog_generation,
                &st.catalog,
                &st.hidden_extras,
                Vec::new(),
                Vec::new(),
            );
            st.review.open = Some(review);
            st.config.clone()
        };
        let page = ui.global::<ReviewData>();
        install_rows(ui, vec![MovieSuggestion::default()]);
        let rows = page.get_suggestions();
        let ticked = MovieSuggestion {
            selected: true,
            ..rows.row_data(0).unwrap()
        };
        rows.set_row_data(0, ticked);
        page.set_selected_count(1);
        page.set_shown(true);

        // Someone else writes another key into the settings file.
        theirs.omdb_api_key = "another".into();
        use_settings(ui, theirs, None, false);
        assert!(page.get_shown());
        assert!(page.get_suggestions().row_data(0).unwrap().selected);
        assert_eq!(page.get_selected_count(), 1);
        {
            let rc = app();
            let st = rc.borrow();
            assert_eq!(st.config.omdb_api_key, "another");
            assert!(st.review.open.is_some());
            // The scan that uses the key comes when the review is closed.
            assert!(st.scan.active.is_none() && st.scan.again);
        }
        assert!(
            ui.get_status_text().ends_with(
                "Rescan queued. It will start after the IMDb search and any match review."
            )
        );
    }

    #[test]
    fn follow_up_scan_reports_checked_choices_without_a_stale_unmatched_total() {
        let text = with_notices("Ready.".into(), vec![verified_counts(1, 2)]);
        assert_eq!(
            text,
            "Ready. Applied 1 match. Skipped 2 due to changes, conflicts or unavailable files."
        );
        assert_eq!(verified_counts(3, 0), "Applied 3 matches.");
    }

    #[test]
    fn review_outcome_reports_only_real_skips_and_keeps_unselected_files_visible() {
        assert_eq!(
            result_message(2, 0, 3),
            "Applied 2 matches. 3 files still unmatched."
        );
        assert_eq!(
            result_message(1, 0, 0),
            "Applied 1 match. No unmatched files left."
        );
        let text = result_message(0, 1, 1);
        assert!(
            text.contains("No matches applied.")
                && text.contains("Skipped 1")
                && text.contains("1 file still unmatched.")
        );
    }

    #[test]
    fn waiting_to_apply_keeps_the_review_summary_filters_and_undo() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        let (root, _, catalog, _, _) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        let review = Review::new(
            1,
            &catalog,
            &BTreeMap::new(),
            found.movies,
            found.television,
        );
        std::fs::remove_dir_all(root).unwrap();
        install_rows(&ui, review.proposals.iter().map(Proposal::row).collect());
        let mut review = Some(review);
        let summary = "Checked ratings. Suggested matches for 2 of 2 files.";
        let review_page = ui.global::<ReviewData>();
        review_page.set_summary(summary.into());
        review_page.set_shown(true);
        review_page.invoke_filter_rows(2, "Old Ink".into());
        review_page.invoke_select_rows(true);
        assert_eq!(review_page.get_selected_count(), 1);

        for (task, launching, completion) in [
            (Some(CatalogueTask::Export), false, "Catalogue exported."),
            (None, true, "Opened the video in the default media player."),
        ] {
            assert!(take_for_apply(&ui, &mut review, task, launching).is_none());
            assert_eq!(review_page.get_summary(), summary);
            assert!(ui.get_show_status() && !ui.get_status_deferred());
            assert!(ui.get_status_text().contains("Apply Selected"));
            set_status(&ui, completion);
            assert_eq!(review_page.get_summary(), summary);
            assert_eq!(ui.get_status_text(), completion);
            assert_eq!(review_page.get_filter(), 2);
            assert_eq!(review_page.get_query(), "Old Ink");
            assert!(review_page.get_rows().row_data(0).unwrap().selected);
            assert!(review_page.get_can_undo());
        }
        review_page.invoke_filter_rows(1, "".into());
        assert_eq!(review_page.get_hidden_count(), 1);
        review_page.invoke_undo();
        assert_eq!(review_page.get_hidden_count(), 0);
        assert_eq!(review_page.get_selected_count(), 0);
        assert!(review.is_some());
    }

    #[test]
    fn temporary_export_and_player_conflicts_keep_the_selected_matches_for_retry() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let (root, _, catalog, _, episode) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        let review = Review::new(
            1,
            &catalog,
            &BTreeMap::new(),
            found.movies,
            found.television,
        );
        install_rows(&ui, review.proposals.iter().map(Proposal::row).collect());
        let review_data = ui.global::<ReviewData>();
        let all = review_data.get_suggestions();
        let index = all.iter().position(|r| r.file == episode).unwrap();
        let mut row = all.row_data(index).unwrap();
        row.selected = true;
        all.set_row_data(index, row);
        selection_summary(&ui, 1, 1);
        filter_review(&ui, 3, "");
        let mut review = Some(review);
        for (task, launching, text) in [
            (Some(CatalogueTask::Export), false, "export"),
            (None, true, "player"),
        ] {
            assert!(take_for_apply(&ui, &mut review, task, launching).is_none());
            assert!(ui.get_status_text().contains(text));
            assert_eq!(review_data.get_filter(), 3);
            assert_eq!(review_data.get_selected_count(), 1);
            assert!(
                review_data
                    .get_suggestions()
                    .row_data(index)
                    .unwrap()
                    .selected
            );
        }
        let ready = take_for_apply(&ui, &mut review, None, false).unwrap();
        let selected = ready.selected(&review_data.get_suggestions());
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].key(), episode);
        assert!(review.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_keeps_watched_and_shelf_changes_made_during_the_search_then_freezes_them() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, drive, mut catalog, film, episode) = mixed_fixture("Old Ink");
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        for (key, shelf) in [(film, "Mystery"), (episode, "Comedy")] {
            let live = catalog.entries.get_mut(key).unwrap();
            live.set_watched(true);
            live.set_shelf_genre(shelf.into());
        }
        let empty = BTreeMap::new();
        let review = Review::new(1, &catalog, &empty, found.movies, found.television);
        assert_eq!(review.proposals.len(), 2);
        let selected = verify(&root, &drive, review.proposals, &cancel).unwrap();
        let accepted = validated(&catalog, &empty, selected, 111);
        assert_eq!(accepted.len(), 2);
        for (proposal, saved) in accepted {
            let key = proposal.key();
            assert!(saved.has_match() && saved.is_watched());
            assert_eq!(saved.shelf_genre(), catalog.entries[key].shelf_genre());
            assert_eq!(saved.fingerprint(), catalog.entries[key].fingerprint());
            let live = catalog.entries.get_mut(key).unwrap();
            if key == film {
                live.set_watched(false);
            } else {
                live.set_shelf_genre("Family".into());
            }
            assert!(proposal.accepted(&catalog, 112).is_none());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accepting_an_earlier_episode_keeps_the_destination_genre_and_the_open_show() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let (root, drive, mut catalog, film, key) = mixed_fixture("Old Ink");
        let cancel = AtomicBool::new(false);
        let hidden = BTreeMap::new();
        let third = "Archive/Lichen Atlas S01E03.mkv";
        let mut existing = catalog.entries[key].clone();
        existing.set_file_path(root.join(third).to_string_lossy().into_owned());
        existing.set_raw_filename("Lichen Atlas S01E03.mkv".into());
        existing.set_shelf_genre("Mystery".into());
        existing.set_manual_match(true);
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_number,
            episode_name,
            series_imdb_id,
            series_imdb_url,
            ..
        } = &mut existing
        {
            *episode_number = 3;
            *episode_name = "Theatre".into();
            *series_imdb_id = "tt9800043200".into();
            *series_imdb_url = omdb::imdb_title_url(series_imdb_id);
        }
        existing.set_episode_imdb_id("tt9800043203");
        catalog.entries.insert(third.into(), existing.clone());
        let film_before = catalog.entries[film].clone();
        let earlier = catalog.entries.get_mut(key).unwrap();
        earlier.set_shelf_genre("Comedy".into());
        earlier.set_watched(true);
        catalog.reindex_series();
        let old_group = catalog.series_links.key(&catalog.entries[key]).unwrap();
        let destination = "id:tt9800043200";
        assert_ne!(old_group, destination);
        let show = build_series_panel(&catalog, &old_group, "Season 1", |_| None).unwrap();
        let series = ui.global::<SeriesData>();
        series.set_state(show.state);
        let covers = ui.global::<CoversData>();
        covers.set_selected(shelf::movie_cover_key(film).into());
        let details_page = ui.global::<DetailsData>();
        details_page.set_state(build_details_state(&catalog, key, false, None).unwrap());

        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        let review = Review::new(1, &catalog, &hidden, Vec::new(), found.television);
        let checked = verify(&root, &drive, review.proposals, &cancel).unwrap();
        let approved = validated(&catalog, &hidden, checked, 111);
        let selection = ViewSelection::capture(&ui, &catalog, None);
        let edits = install_matches(&mut catalog, &hidden, approved);
        assert_eq!(edits.keys.into_iter().collect::<Vec<_>>(), [key]);
        selection.restore(
            &ui,
            &catalog,
            &Default::default(),
            &merge::MergeSummary::default(),
        );
        assert_eq!(catalog.entries[third], existing);
        assert_eq!(catalog.entries[film], film_before);
        assert_eq!(catalog.entries[key].shelf_genre(), "Mystery");
        assert!(catalog.entries[key].is_watched());
        assert_eq!(covers.get_selected(), shelf::movie_cover_key(film));
        assert_eq!(
            series.get_state().cover_key,
            shelf::series_cover_key(destination)
        );
        assert!(series.get_state().visible && details_page.get_state().visible);
        let details = build_details_state(&catalog, key, false, None).unwrap();
        assert_eq!(details.genre, "Mystery");
        assert_eq!(details.headline, "Old Ink");
        assert_eq!(shelf::series_episodes(&catalog, destination).len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_watched_edit_cannot_hide_a_new_match_or_changed_filename_before_review() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, _, mut catalog, film, episode) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        let movie = catalog.entries.get_mut(film).unwrap();
        movie.set_watched(true);
        movie.set_raw_filename("A Different Film.mkv".into());
        let show = catalog.entries.get_mut(episode).unwrap();
        show.set_shelf_genre("Comedy".into());
        assert!(show.set_episode_imdb_id("tt9800043299"));
        let review = Review::new(
            1,
            &catalog,
            &BTreeMap::new(),
            found.movies,
            found.television,
        );
        assert!(review.proposals.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsearchable_movie_titles_and_conflicting_show_years_are_directed_to_fix_match() {
        let (root, _, mut catalog, film, episode) = mixed_fixture("Old Ink");
        if let AxonCatalogRecord::Movie { title, .. } = catalog.entries.get_mut(film).unwrap() {
            *title = "…?!".into();
        }
        if let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            ..
        } = catalog.entries.get_mut(episode).unwrap()
        {
            *show_name = "Lichen Atlas (2017)".into();
            *year_display = "2021".into();
        }
        catalog.reindex_series();
        for key in [film, episode] {
            let row = &catalog.entries[key];
            assert!(!row.has_match() && imdb_search::needs_fix(row));
        }
        for (scope, key) in [(Scope::Unmatched, film), (Scope::MissingRatings, episode)] {
            let list = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
            assert!(
                list.rows[list.index[key]]
                    .detail
                    .starts_with("Use Fix Match")
            );
        }
        if let AxonCatalogRecord::Movie { title, .. } = catalog.entries.get_mut(film).unwrap() {
            *title = "1917".into();
        }
        assert!(movies::eligible(&catalog.entries[film]));
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } =
            catalog.entries.get_mut(episode).unwrap()
        {
            *year_display = "2017 - 2021".into();
        }
        assert!(tv::eligible(&catalog.entries[episode]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_keeps_an_imdb_placeholder_out_of_the_episode_title_search() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, _, catalog, _, episode) = mixed_fixture("Episode #1.2");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        let mut rows: Vec<_> = found
            .television
            .into_iter()
            .map(|s| Proposal::Television(s).row())
            .collect();
        assert_eq!(rows.len(), 1);
        let row = rows.pop().unwrap();
        assert_eq!(row.file.as_str(), episode);
        assert!(row.title.contains("Episode #1.2"));
        assert!(row.episode_title.is_empty());
        let source = ModelRc::new(VecModel::from(vec![row]));
        for (query, count) in [
            ("Episode #", 0),
            ("Lichen Atlas", 1),
            ("tt9800043202", 1),
            (episode, 1),
        ] {
            let (shown, _) = filtered_rows(source.clone(), 2, query, 0, "");
            assert_eq!(shown.row_count(), count, "{query}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mixed_episode_filenames_review_and_save_in_episode_order() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, drive, mut catalog, film, second) = mixed_fixture("Old Ink");
        let first = "Lichen Atlas S1E1.mkv";
        let third = "Lichen Atlas 01x03.mkv";
        for (file, number) in [(first, 1), (third, 3)] {
            let path = root.join(file);
            std::fs::write(&path, file).unwrap();
            let parsed = parser::ParsedMediaFilename {
                title: "Lichen Atlas".into(),
                year: Some("2017".into()),
                season: Some(1),
                episode: Some(number),
                ..Default::default()
            };
            let facts = FileFacts::new(&path, compute_fingerprint(&path).unwrap());
            catalog
                .entries
                .insert(file.into(), omdb::unmatched_record(&parsed, facts, 100));
        }
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        let review = Review::new(
            1,
            &catalog,
            &BTreeMap::new(),
            found.movies,
            found.television,
        );
        let keys: Vec<_> = review.proposals.iter().map(Proposal::key).collect();
        assert_eq!(keys, [film, first, second, third]);
        let mut rows: Vec<_> = review.proposals.iter().map(Proposal::row).collect();
        assert!(rows.iter().all(|r| !r.selected));
        let proposals = ModelRc::new(VecModel::from(rows.clone()));
        for (query, expected) in [
            ("tt9800043200", vec![first, second, third]),
            (
                "https://www.imdb.com/title/tt9800043200/?ref_=nm",
                vec![first, second, third],
            ),
            ("tt9800043202", vec![second]),
            ("tt9800043100", vec![film]),
            ("Lichen Atlas", vec![film, first, second, third]),
            ("Old Ink", vec![second]),
            ("Lichen Atlas 01x03.mkv", vec![third]),
            ("S01E02", vec![]),
            ("01x03", vec![]),
            ("Episode 2", vec![]),
        ] {
            let (shown, hidden) = filtered_rows(proposals.clone(), 0, query, 0, "");
            assert_eq!(hidden, 0);
            assert_eq!(
                shown.iter().map(|r| r.file.to_string()).collect::<Vec<_>>(),
                expected,
                "{query}"
            );
        }
        rows[1].source_index = 1;
        rows[1].selected = true;
        let selected = review.selected(&ModelRc::new(VecModel::from(rows)));
        let checked = verify(&root, &drive, selected, &cancel).unwrap();
        assert_eq!(checked.len(), 1);
        assert_eq!(checked[0].key(), first);
        let accepted = checked[0].accepted(&catalog, 111).unwrap();
        assert_eq!(accepted.title_imdb_id(), "tt9800043201");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_claim_on_an_unselected_supporting_episode_invalidates_a_spelling_match() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, _, mut catalog, film, episode) = mixed_fixture("Old Ink");
        let third = "Lichen Atlas S01E03.mkv";
        let first = "Lichen Atlas S01E01.mkv";
        for (key, number, name) in [
            (first, 1, "New Paper"),
            (episode, 2, "Old Ink"),
            (third, 3, "Theater"),
        ] {
            let parsed = parser::ParsedMediaFilename {
                title: "Lichen Atlas".into(),
                year: Some("2017".into()),
                season: Some(1),
                episode: Some(number),
                episode_title: Some(name.into()),
            };
            let path = root.join(key);
            std::fs::write(&path, key).unwrap();
            let facts = FileFacts::new(&path, compute_fingerprint(&path).unwrap());
            catalog
                .entries
                .insert(key.into(), omdb::unmatched_record(&parsed, facts, 100));
        }
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        let witness = found.television.iter().find(|s| s.key == first).unwrap();
        let mut conflict = witness.accepted(&catalog, 111).unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut conflict {
            *episode_number = 5;
        }
        // The first episode is evidence for the third. Watching it during
        // the download does not change its title or numbering.
        catalog.entries.get_mut(first).unwrap().set_watched(true);
        catalog
            .entries
            .get_mut(episode)
            .unwrap()
            .set_shelf_genre("Comedy".into());
        let empty = BTreeMap::new();
        let review = Review::new(1, &catalog, &empty, found.movies, found.television);
        let selected: Vec<_> = review
            .proposals
            .into_iter()
            .filter(|proposal| proposal.key() == film || proposal.key() == third)
            .collect();
        assert_eq!(selected.len(), 2);
        catalog.entries.insert("other.mkv".into(), conflict);
        let approved = validated(&catalog, &empty, selected, 112);
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0].0.key(), film);
        let remaining = search_in(&catalog, SearchScope::Unmatched, 113, &cancel, &root).unwrap();
        assert_eq!(remaining.television.len(), 1);
        assert_eq!(remaining.television[0].key, episode);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mixed_review_rechecks_episode_claims_before_display_and_again_after_verification() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, drive, mut catalog, film, episode) = mixed_fixture("Old Ink");
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        let mut saved = found.television[0].accepted(&catalog, 111).unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut saved {
            *episode_number += 1;
        }
        let hidden = BTreeMap::from([("extra.mkv".into(), saved.clone())]);
        let filtered = Review::new(
            1,
            &catalog,
            &hidden,
            found.movies.clone(),
            found.television.clone(),
        );
        assert_eq!(filtered.proposals.len(), 1);
        assert_eq!(filtered.proposals[0].key(), film);

        // An earlier review may already have been shown when a separate Fix
        // Match finishes. The selected file itself has not changed.
        let empty = BTreeMap::new();
        let review = Review::new(1, &catalog, &empty, found.movies, found.television);
        let selected = verify(&root, &drive, review.proposals, &cancel).unwrap();
        assert_eq!(selected.len(), 2);
        catalog.entries.insert("other.mkv".into(), saved);
        let before = catalog.clone();
        let approved = validated(&catalog, &empty, selected, 112);
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0].0.key(), film);
        assert!(approved[0].1.is_manual_match());
        assert_eq!(catalog, before);
        assert!(!catalog.entries[episode].has_match());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn approval_keeps_new_file_numbers_for_legacy_matches_after_checking_the_snapshot() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        use std::fs;

        let (root, drive, mut catalog, film, episode) = mixed_fixture("Old Ink");
        let cancel = AtomicBool::new(false);
        let hidden = BTreeMap::new();
        for row in catalog.entries.values_mut() {
            row.set_fingerprint(row.fingerprint().content_stamp());
        }
        let check = |catalog: &AxonDirectoryCatalog| {
            let found = search_in(catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
            let review = Review::new(1, catalog, &hidden, found.movies, found.television);
            assert_eq!(review.proposals.len(), 2);
            verify_selection(&root, &drive, review.proposals, &cancel).unwrap()
        };
        // A live edit during verification must still invalidate that choice.
        let checked = check(&catalog);
        catalog.entries.get_mut(episode).unwrap().set_watched(true);
        let approved = checked.approved(&catalog, &hidden, 111);
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0].0.key(), film);
        assert!(catalog.entries[film].fingerprint().object.is_none());

        let approved = check(&catalog).approved(&catalog, &hidden, 112);
        assert_eq!(approved.len(), 2);
        let edits = install_matches(&mut catalog, &hidden, approved);
        assert_eq!(edits.keys.len(), 2);
        assert!(catalog.entries[episode].is_watched());
        for key in [film, episode] {
            let path = root.join(key);
            let saved = *catalog.entries[key].fingerprint();
            assert!(saved.object.is_some());
            assert_eq!(saved, compute_fingerprint(&path).unwrap());
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            // Keep the old file alive so the replacement cannot reuse its number.
            fs::rename(&path, path.with_extension("backup")).unwrap();
            fs::write(&path, vec![b'x'; key.len()]).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            let replacement = compute_fingerprint(&path).unwrap();
            assert_eq!(saved.content_stamp(), replacement.content_stamp());
            assert!(!rematch::same_file(saved, replacement));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mixed_review_checks_only_selected_files_and_rejects_a_replaced_episode() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        use std::fs;
        let (root, drive, catalog, film, episode) = mixed_fixture("Old Ink");
        let cancel = AtomicBool::new(false);
        let new_review = || {
            let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
            Review::new(
                1,
                &catalog,
                &BTreeMap::new(),
                found.movies,
                found.television,
            )
        };
        let review = new_review();
        let rows = ModelRc::new(VecModel::from(
            review
                .proposals
                .iter()
                .map(Proposal::row)
                .collect::<Vec<_>>(),
        ));
        assert_eq!(rows.row_count(), 2);
        let mut movie = rows.row_data(0).unwrap();
        let mut tv = rows.row_data(1).unwrap();
        assert!(!movie.selected && !tv.selected);
        assert!(movie.reason.starts_with("Movies") && tv.reason.starts_with("Television"));
        assert_eq!(
            review.proposals[1].page(),
            omdb::imdb_title_url("tt9800043202")
        );
        tv.source_index = 1;
        tv.selected = true;
        rows.set_row_data(1, tv);
        let only_tv = verify(&root, &drive, review.selected(&rows), &cancel).unwrap();
        assert_eq!(only_tv.len(), 1);
        assert_eq!(only_tv[0].key(), episode);
        assert_eq!(
            only_tv[0]
                .accepted(&catalog, 111)
                .unwrap()
                .details()
                .imdb_rating,
            "7.6"
        );
        let both = new_review();
        movie.selected = true;
        rows.set_row_data(0, movie);
        fs::write(root.join(episode), b"new contents").unwrap();
        let checked = verify(&root, &drive, both.selected(&rows), &cancel).unwrap();
        assert_eq!(checked.len(), 1);
        assert_eq!(checked[0].key(), film);
        assert!(!catalog.entries[film].has_match() && !catalog.entries[episode].has_match());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_filters_find_the_same_rows_whatever_the_case_of_its_letters() {
        let film = |source_index, title: &str, file: &str| MovieSuggestion {
            source_index,
            title: title.into(),
            file: file.into(),
            ..Default::default()
        };
        let episode = |source_index, show: &str, name: &str, file: &str| MovieSuggestion {
            source_index,
            television: true,
            show_title: show.into(),
            episode_title: name.into(),
            file: file.into(),
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            film(0, "Éclat de rire", "Films/Éclat.de.rire.2010.mkv"),
            film(1, "Die Straße", "Films/Die.Straße.1999.mkv"),
            episode(2, "Ὀδύσσεια", "Ἰθάκη", "TV/Ὀδύσσεια/Ἰθάκη.mkv"),
            episode(
                3,
                "Northern Lights",
                "The Long Night",
                "TV/Northern.Lights/Long.Night.mkv",
            ),
            film(4, "Alpha", "Films/Alpha.mkv"),
        ]));
        let shown = |query: &str| {
            let (rows, _) = filtered_rows(all.clone(), 0, query, 0, "");
            rows.iter().map(|row| row.source_index).collect::<Vec<_>>()
        };
        for row in all.iter() {
            let name = row.file.rsplit('/').next().unwrap_or_default().to_owned();
            for text in [
                row.title.to_string(),
                row.show_title.to_string(),
                row.episode_title.to_string(),
                name,
            ] {
                if text.is_empty() {
                    continue;
                }
                let spelt = shown(&text);
                assert!(spelt.contains(&row.source_index), "{text}");
                for variant in shelf::case_variants(&text) {
                    assert_eq!(shown(&variant), spelt, "{text} filtered as {variant}");
                }
            }
        }
    }

    #[test]
    fn review_path_does_not_redirect_an_already_matched_copy_to_a_suggestion() {
        let catalog = ["TV/Case.mkv".to_string(), "TV/case.mkv".to_string()];
        let suggestion = MovieSuggestion {
            file: "TV/case.mkv".into(),
            ..Default::default()
        };
        for (query, visible) in [
            (r"D:\Media\TV\Case.mkv", false),
            (r"D:\Media\TV\CASE.MKV", false),
            (r"D:\Media\TV\case.mkv", true),
            ("TV/Case.mkv", false),
            ("TV/case.mkv", true),
        ] {
            let search = ReviewSearch::library_video(query, r"D:\Media", catalog.iter());
            assert_eq!(search.matches(&suggestion), visible, "{query}");
        }
        let unique = ReviewSearch::library_video("tv/CASE.MKV", "", catalog[1..].iter());
        assert!(unique.matches(&suggestion));
    }

    #[test]
    fn review_complete_filename_outside_the_review_cannot_tick_a_longer_name() {
        for (short, long, television) in [
            ("Films/North.mkv", "Films/True North.mkv", false),
            ("TV/Été.S01E01.mkv", "TV/Un Été.S01E01.mkv", true),
        ] {
            let item = MovieSuggestion {
                file: long.into(),
                television,
                ..Default::default()
            };
            let query = short.rsplit('/').next().unwrap().to_uppercase();
            let all = ModelRc::new(VecModel::from(vec![item.clone()]));
            let search = ReviewSearch::library_video(&query, "", [short, long]);
            let shown = ModelRc::new(all.clone().filter(move |row| search.matches(row)));
            assert_eq!(shown.row_count(), 0, "{short}");
            assert!(revise_shown(&all, &shown, true).is_none());
            // The same ending still works for a partial search when the
            // library contains no video with that complete filename.
            let partial = ReviewSearch::library_video(&query, "", [long]);
            assert!(partial.matches(&item), "{long}");
        }
    }

    #[test]
    fn review_exact_names_in_later_batches_still_exclude_longer_suggestions() {
        resources::worker_limit();
        let window = parallel::ROW_BATCH;
        let other = "TV/Another title.mkv";
        for (query, exact, longer) in [
            ("NORTH.MKV", "Matched/North.mkv", "Review/True North.mkv"),
            (
                "ÉTÉ STRASSE.MKV",
                "Matched/E\u{301}té Straße.mkv",
                "Review/Un Été Straße.mkv",
            ),
        ] {
            let row = MovieSuggestion {
                file: longer.into(),
                ..Default::default()
            };
            for at in [0, 64 + window - 1, 64 + window, 2 * window + 97] {
                let mut read = 0;
                let files = std::iter::repeat_n(other, at)
                    .chain([exact])
                    .chain(std::iter::repeat_n(other, 2 * window))
                    .inspect(|_| read += 1);
                let search = ReviewSearch::library_video(query, "", files);
                assert!(!search.matches(&row));
                assert!((at + 1..=at + window).contains(&read));
                if at == 0 {
                    assert_eq!(read, 1);
                }
            }
            // When no exact name exists, the same text still matches a suffix.
            let partial =
                ReviewSearch::library_video(query, "", std::iter::repeat_n(other, 2 * window));
            assert!(partial.matches(&row));
        }
    }

    #[test]
    fn review_numeric_movie_search_excludes_incidental_id_duration_and_rating_digits() {
        let item = |source_index, title: &str, detail: &str| MovieSuggestion {
            source_index,
            title: title.into(),
            detail: detail.into(),
            file: format!("Film {source_index}.mkv").into(),
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            item(0, "1917 (2019)", "tt8579674 · 119 min · IMDb 8.2"),
            item(
                1,
                "A Different Film (2024)",
                "tt1917123 · 191 min · IMDb 7.8 · Drama",
            ),
            item(2, "7.8 (2020)", "tt0000123 · 103 min"),
        ]));
        for (query, expected) in [("1917", 0), ("7.8", 2), ("tt1917", 1), ("Drama", 1)] {
            let (shown, _) = filtered_rows(all.clone(), 1, query, 0, "");
            let selected = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                selected
                    .iter()
                    .filter(|row| row.selected)
                    .map(|row| row.source_index)
                    .collect::<Vec<_>>(),
                [expected],
                "{query}"
            );
        }
        assert_eq!(filtered_rows(all, 1, "103", 0, "").0.row_count(), 0);
    }

    #[test]
    fn review_full_imdb_ids_do_not_select_longer_ids_or_old_filename_claims() {
        let item = |source_index, file: &str, detail: &str| MovieSuggestion {
            source_index,
            file: file.into(),
            detail: detail.into(),
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            item(0, "A.mkv", "tt1234567   ·   92 min"),
            item(1, "B.mkv", "tt12345678   ·   108 min"),
            item(2, "C.tt1234567.mkv", "tt9876543"),
        ]));
        for query in [
            "TT1234567",
            "https://www.imdb.com/title/tt1234567/?ref_=tt12345678",
        ] {
            let (shown, _) = filtered_rows(all.clone(), 0, query, 0, "");
            let next = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                next.iter().map(|r| r.selected).collect::<Vec<_>>(),
                [true, false, false]
            );
        }
        let (partial, _) = filtered_rows(all, 0, "tt1234", 0, "");
        assert_eq!(partial.row_count(), 3);
    }

    #[test]
    fn review_pasted_paths_limit_select_shown_to_the_right_library_and_copy() {
        let item = |source_index, file: &str| MovieSuggestion {
            source_index,
            file: file.into(),
            television: true,
            selected: source_index == 1,
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            item(0, "TV/Signal Ridge/S02E05.mkv"),
            item(1, "Other TV/Signal Ridge/S02E05.mkv"),
            item(2, "TV/Signal Ridge/S02E50.mkv"),
        ]));
        for (root, query) in [
            (r"D:\Library", r#""D:\Library\TV\Signal Ridge\S02E05.mkv""#),
            (r"D:\Library\", "d:/LIBRARY/TV/Signal Ridge/S02E05.MKV"),
            (r"\\?\D:\Library", r"D:\Library\TV\Signal Ridge\S02E05.mkv"),
            (r"D:\Library", r"\\?\D:\Library\TV\Signal Ridge\S02E05.mkv"),
            (
                r"\\?\UNC\Server\Films",
                r"\\server\films\TV\Signal Ridge\S02E05.mkv",
            ),
            (
                r"\\Server\Films",
                r"\\?\UNC\server\films\TV\Signal Ridge\S02E05.mkv",
            ),
            (r"D:\Library", r"TV\Signal Ridge\S02E05.mkv"),
            (r"D:\Library", "TV/Signal Ridge/S02E05.mkv"),
            (
                r"\\Server\Films",
                r"\\server\films\TV\Signal Ridge\S02E05.mkv",
            ),
        ] {
            let (shown, hidden) = filtered_rows(all.clone(), 2, query, 1, root);
            assert_eq!((shown.row_count(), hidden), (1, 1), "{query}");
            let next = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                next.iter().map(|row| row.selected).collect::<Vec<_>>(),
                [true, true, false]
            );
        }
        for (query, expected) in [
            (r"E:\Library\TV\Signal Ridge\S02E05.mkv", 0),
            (r"D:\Library\TV\Signal Ridge\S02E05.mkv\", 0),
            (r"D:\Library\TV\..\TV\Signal Ridge\S02E05.mkv", 0),
            (r"D:\Library Two\TV\Signal Ridge\S02E05.mkv", 0),
            (r"\\?\D:\Library.\TV\Signal Ridge\S02E05.mkv", 0),
            (r"\\?\D:\Library\..\TV\Signal Ridge\S02E05.mkv", 0),
            (r#""S02E05.mkv""#, 2),
            ("S2E5", 0),
            ("S02E05", 0),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 2, query, 1, r"D:\Library");
            assert_eq!(shown.row_count(), expected, "{query}");
        }
    }

    #[test]
    fn review_pasted_paths_keep_case_and_unicode_distinctions_when_selecting() {
        let paths = [
            "TV/Case.mkv",
            "TV/case.mkv",
            "TV/Straße.mkv",
            "TV/Strasse.mkv",
            "TV/Café.mkv",
            "TV/Cafe\u{301}.mkv",
        ];
        let rows = paths
            .iter()
            .enumerate()
            .map(|(index, &file)| MovieSuggestion {
                file: file.into(),
                source_index: index as i32,
                television: true,
                selected: false,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let all = ModelRc::new(VecModel::from(rows));
        for (index, file) in paths.iter().enumerate() {
            for query in [
                file.to_string(),
                format!(r"D:\Library\{}", file.replace('/', r"\")),
            ] {
                let (shown, _) = filtered_rows(all.clone(), 2, &query, 0, r"D:\Library");
                assert_eq!(shown.row_count(), 1, "{query}");
                let next = revise_shown(&all, &shown, true).unwrap();
                assert_eq!(
                    next.iter()
                        .filter(|r| r.selected)
                        .map(|r| r.source_index)
                        .collect::<Vec<_>>(),
                    [index as i32],
                    "{query}"
                );
            }
        }
        // Neither of two case-sensitive entries is an exact match.
        let (ambiguous, _) = filtered_rows(all.clone(), 0, "TV/CASE.MKV", 0, r"D:\Library");
        assert_eq!(ambiguous.row_count(), 0);
        assert!(revise_shown(&all, &ambiguous, true).is_none());
        let (unique, _) = filtered_rows(all, 2, "TV/STRASSE.MKV", 0, r"D:\Library");
        assert_eq!(unique.row_count(), 1);
        assert_eq!(unique.row_data(0).unwrap().source_index, 3);
    }

    #[test]
    fn review_title_apostrophes_preserve_filename_spelling_and_hidden_choices() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        install_rows(
            &ui,
            vec![
                MovieSuggestion {
                    file: "TV/Schitt's.Creek.S01E02.mkv".into(),
                    show_title: "Schitt's Creek".into(),
                    show_years: "2015 - 2020".into(),
                    episode_title: "It’s a Party".into(),
                    television: true,
                    ..Default::default()
                },
                MovieSuggestion {
                    file: "Movies/Oceans.Eleven.mkv".into(),
                    title: "Ocean’s Eleven (2001)".into(),
                    ..Default::default()
                },
            ],
        );
        ui.global::<ReviewData>().invoke_toggle(1);
        for term in [
            "Schitt’s Creek",
            "Schitt’s Creek (2015)",
            "It's a Party",
            "Schitt's.Creek.S01E02.mkv",
        ] {
            ui.global::<ReviewData>().invoke_filter_rows(2, term.into());
            assert_eq!(
                ui.global::<ReviewData>().get_rows().row_count(),
                1,
                "{term}"
            );
            assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 1);
        }
        ui.global::<ReviewData>().invoke_select_rows(true);
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 2);
        for term in ["Schitt’s.Creek.S01E02.mkv", "S01E02"] {
            ui.global::<ReviewData>().invoke_filter_rows(2, term.into());
            assert_eq!(
                ui.global::<ReviewData>().get_rows().row_count(),
                0,
                "{term}"
            );
        }
        ui.global::<ReviewData>()
            .invoke_filter_rows(1, "Ocean's Eleven".into());
        assert_eq!(ui.global::<ReviewData>().get_rows().row_count(), 1);
        assert!(
            ui.global::<ReviewData>()
                .get_rows()
                .row_data(0)
                .unwrap()
                .selected
        );
        assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 1);
    }

    #[test]
    fn review_complete_filenames_limit_select_shown_and_keep_hidden_ticks() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        let video = |file: &str, television| MovieSuggestion {
            file: file.into(),
            television,
            ..Default::default()
        };
        install_rows(
            &ui,
            vec![
                video("North/North.S01E01.mkv", true),
                video("True North/True North.S01E01.mkv", true),
                video("Movies/North.mkv", false),
                video("Movies/True North.mkv", false),
            ],
        );
        let visible = || {
            ui.global::<ReviewData>()
                .get_rows()
                .iter()
                .map(|row| row.source_index)
                .collect::<Vec<_>>()
        };
        let ticks = || {
            ui.global::<ReviewData>()
                .get_suggestions()
                .iter()
                .filter(|row| row.selected)
                .map(|row| row.source_index)
                .collect::<Vec<_>>()
        };
        ui.global::<ReviewData>().invoke_toggle(3);
        ui.global::<ReviewData>()
            .invoke_filter_rows(2, r#""NORTH.S01E01.MKV""#.into());
        assert_eq!(visible(), [0]);
        assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 1);
        ui.global::<ReviewData>().invoke_select_rows(true);
        assert_eq!(ticks(), [0, 3]);
        assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 1);
        ui.global::<ReviewData>()
            .invoke_filter_rows(1, "North.mkv".into());
        assert_eq!(visible(), [2]);
        assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 2);
        ui.global::<ReviewData>().invoke_select_rows(true);
        assert_eq!(ticks(), [0, 2, 3]);
        ui.global::<ReviewData>().invoke_undo();
        assert_eq!(ticks(), [0, 3]);
        // A hidden exact filename must not turn into a partial hit on another file.
        ui.global::<ReviewData>()
            .invoke_filter_rows(3, "North.mkv".into());
        assert!(visible().is_empty());
        assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 2);
        ui.global::<ReviewData>().invoke_select_rows(false);
        assert_eq!(ticks(), [0, 3]);
        ui.global::<ReviewData>()
            .invoke_filter_rows(2, "North.S01".into());
        assert_eq!(visible(), [0, 1]);
        ui.global::<ReviewData>()
            .invoke_filter_rows(1, "orth.mkv".into());
        assert_eq!(visible(), [2, 3]);
    }

    #[test]
    fn review_dated_labels_do_not_select_remakes_or_stale_folders() {
        let row = |source_index, name: &str, years: &str, television: bool| MovieSuggestion {
            source_index,
            television,
            title: format!("{name} ({years})").into(),
            show_title: if television { name.into() } else { "".into() },
            show_years: if television { years.into() } else { "".into() },
            file: format!("River [2004]/River (2004)/Video {source_index}.mkv").into(),
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            row(0, "River", "2004", false),
            row(1, "East River", "2004", false),
            row(2, "River", "2021", false),
            row(3, "River [2004]", "2004 - 2009", true),
            row(4, "East River", "2004 - 2009", true),
            row(5, "River", "2021", true),
            row(6, "1917", "2019", false),
            row(7, "River", "2004 - Present", true),
        ]));
        for (term, expected) in [
            ("River [2004]", vec![0, 3, 7]),
            ("RIVER (2004)", vec![0, 3, 7]),
            ("River [2004–2009]", vec![3]),
            ("River (2004—present)", vec![7]),
            ("River [2021]", vec![2, 5]),
            ("1917 [2019]", vec![6]),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 0, term, 0, "");
            let next = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                next.iter()
                    .filter(|r| r.selected)
                    .map(|r| r.source_index)
                    .collect::<Vec<_>>(),
                expected,
                "{term}"
            );
        }
        assert_eq!(
            filtered_rows(all, 0, "River [2009]", 0, "").0.row_count(),
            0
        );
    }
    #[test]
    fn numeric_movie_queries_in_review_do_not_hit_fragments_of_a_release_year() {
        let all = ModelRc::new(VecModel::from(vec![
            MovieSuggestion {
                title: "Dune (2024)".into(),
                file: "Dune.2024.mkv".into(),
                detail: "tt1234524 · 124 min".into(),
                ..Default::default()
            },
            MovieSuggestion {
                source_index: 1,
                title: "24 Hours (2012)".into(),
                ..Default::default()
            },
        ]));
        for (query, expected) in [
            ("24", 1),
            ("2024", 0),
            ("Dune.2024.mkv", 0),
            ("tt1234524", 0),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 1, query, 0, "");
            assert_eq!(shown.row_count(), 1, "{query}");
            assert_eq!(shown.row_data(0).unwrap().source_index, expected, "{query}");
        }
    }

    #[test]
    fn review_series_start_year_finds_the_right_production_and_its_episodes() {
        let item = |source_index, show: &str, years: &str| MovieSuggestion {
            source_index,
            show_title: show.into(),
            show_years: years.into(),
            file: format!("{show}/S01E0{source_index}.mkv").into(),
            television: true,
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            item(0, "Meadow", "2019 - Present"),
            item(1, "Meadow", "2019 - Present"),
            item(2, "Meadow", "2013 - 2019"),
            item(3, "East Meadow", "2019 - 2022"),
        ]));
        for (query, expected) in [
            ("MEADOW (2019)", vec![0, 1]),
            ("Meadow (2013)", vec![2]),
            ("Meadow (2013 - 2019)", vec![2]),
            ("East Meadow (2019)", vec![3]),
            ("2019", vec![]),
            ("Meadow", vec![0, 1, 2, 3]),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 2, query, 0, "");
            assert_eq!(
                shown.iter().map(|r| r.source_index).collect::<Vec<_>>(),
                expected,
                "{query}"
            );
        }
    }

    #[test]
    fn review_title_and_year_do_not_tick_a_different_production_or_stale_folder() {
        let row = |source_index, show: &str, years: &str, television: bool| MovieSuggestion {
            source_index,
            television,
            title: format!("{show} ({years})").into(),
            show_title: if television { show.into() } else { "".into() },
            show_years: if television { years.into() } else { "".into() },
            file: format!("Meadow (2019)/Video {source_index}.mkv").into(),
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            row(0, "Meadow", "2019", false),
            row(1, "East Meadow", "2019", false),
            row(2, "Meadow", "2018", false),
            row(3, "Meadow", "2019 - 2022", true),
            row(4, "East Meadow", "2019", true),
            row(5, "Meadow", "2018", true),
            row(6, "East Meadow", "2019 - 2022", true),
            MovieSuggestion {
                episode_title: "The River (1984)".into(),
                ..row(7, "Lake", "2021", true)
            },
        ]));
        for (query, indices) in [
            ("MEADOW (2019)", vec![0, 3]),
            ("Meadow (2018)", vec![2, 5]),
            ("Meadow (2019 - 2022)", vec![3]),
            ("East Meadow (2019)", vec![1, 4, 6]),
            ("The River (1984)", vec![7]),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 0, query, 0, "");
            let next = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                next.iter()
                    .filter(|r| r.selected)
                    .map(|r| r.source_index)
                    .collect::<Vec<_>>(),
                indices,
                "{query}"
            );
        }
    }

    #[test]
    fn review_pasted_year_ranges_only_select_the_requested_run() {
        let tv = |source_index, show: &str, years: &str| MovieSuggestion {
            source_index,
            television: true,
            show_title: show.into(),
            show_years: years.into(),
            file: format!("Meadow (2019–2022)/Video {source_index}.mkv").into(),
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            tv(0, "Meadow", "2019 - 2022"),
            tv(1, "East Meadow", "2019 - 2022"),
            tv(2, "Meadow", "2019 - Present"),
            tv(3, "East Meadow", "2019 - Present"),
            tv(4, "Meadow", "2018 - 2022"),
            MovieSuggestion {
                source_index: 5,
                title: "A Movie (2021)".into(),
                file: "Meadow (2019–2022)/A Movie.mkv".into(),
                ..Default::default()
            },
            MovieSuggestion {
                episode_title: "The War (1914–1918)".into(),
                ..tv(6, "Other", "2020")
            },
        ]));
        for (term, expected) in [
            ("Meadow (2019–2022)", 0),
            ("Meadow (2019-2022)", 0),
            ("MEADOW (2019 — 2022)", 0),
            ("Meadow (2019 - Present)", 2),
            ("Meadow (2019–present)", 2),
            ("The War (1914–1918)", 6),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 0, term, 0, "");
            let next = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                next.iter()
                    .filter(|r| r.selected)
                    .map(|r| r.source_index)
                    .collect::<Vec<_>>(),
                [expected],
                "{term}"
            );
        }
        assert_eq!(
            filtered_rows(all, 0, "Meadow (2019–2021)", 0, "")
                .0
                .row_count(),
            0
        );
    }

    #[test]
    fn review_numbered_filenames_require_the_entire_basename() {
        let item = |source_index, file: &str| MovieSuggestion {
            source_index,
            file: file.into(),
            television: true,
            ..Default::default()
        };
        for name in ["S02E05.mkv", "S02E05.264", "2x5.mp4", "Episode 5.wtv"] {
            let all = ModelRc::new(VecModel::from(vec![
                item(0, &format!("One/{name}")),
                item(1, &format!("Two/Show.{name}")),
                item(2, &format!("Three/{name}/Different.mkv")),
                item(3, &format!("Four/{name}")),
            ]));
            let (shown, _) = filtered_rows(all.clone(), 2, &name.to_ascii_uppercase(), 0, "");
            let next = revise_shown(&all, &shown, true).unwrap();
            assert_eq!(
                next.iter().map(|r| r.selected).collect::<Vec<_>>(),
                [true, false, false, true],
                "{name}"
            );
            let (shown, _) = filtered_rows(all, 2, &format!("Show.{name}"), 0, "");
            assert_eq!(shown.row_count(), 1);
            assert_eq!(shown.row_data(0).unwrap().source_index, 1);
        }
    }

    #[test]
    fn review_numeric_titles_match_only_the_exact_show_or_episode() {
        for title in ["9-1-1", "19-2", "11.22.63"] {
            let item = |source_index, show: &str, episode: &str| MovieSuggestion {
                source_index,
                show_title: show.into(),
                episode_title: episode.into(),
                file: format!("TV/{title}.S01E05-S01E06.mkv").into(),
                television: true,
                ..Default::default()
            };
            let all = ModelRc::new(VecModel::from(vec![
                item(0, &format!(" {title} "), "Pilot"),
                item(1, "Signal Ridge", title),
                item(2, &format!("{title} Revisited"), "A Return"),
            ]));
            let (shown, _) = filtered_rows(all.clone(), 2, title, 0, "");
            assert_eq!(
                shown.iter().map(|r| r.source_index).collect::<Vec<_>>(),
                [0, 1],
                "{title}"
            );
            let (shown, _) = filtered_rows(all, 2, "S01E05-S01E06", 0, "");
            assert_eq!(shown.row_count(), 0);
        }
    }

    #[test]
    fn review_ignores_episode_numbers_but_preserves_real_titles_and_filenames() {
        let item = |source_index, name: &str, episode: &str| MovieSuggestion {
            file: format!("TV/{name}/{name}.S02E05.mkv").into(),
            title: format!("{name} (2025) · S02E05 · {episode}").into(),
            detail: "tt1234567 · Episode 5 · Series 8.1 (tt6543215)".into(),
            source_index,
            show_title: name.into(),
            show_years: "2025".into(),
            episode_title: episode.into(),
            television: true,
            selected: source_index == 0,
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            item(0, "Signal Ridge", "North Shore"),
            item(1, "24", "Café"),
            item(2, "The Valley", "42"),
        ]));
        for query in [
            "S2E5",
            "s02e05",
            "02x05",
            "2x5",
            "5",
            "Episode 5",
            "Season 2 Episode 5",
            "2025",
            "Signal Ridge 2x5",
        ] {
            let (shown, hidden) = filtered_rows(all.clone(), 2, query, 1, "");
            assert_eq!((shown.row_count(), hidden), (0, 1), "{query}");
            assert!(revise_shown(&all, &shown, true).is_none());
        }
        for (query, expected) in [
            ("24", 1),
            ("42", 2),
            (" CAFE\u{301} ", 1),
            ("north shore", 0),
            ("The Valley (2025)", 2),
            ("Signal Ridge.S02E05.mkv", 0),
            ("The Valley.S02E05.mkv", 2),
        ] {
            let (shown, _) = filtered_rows(all.clone(), 2, query, 1, "");
            assert_eq!(shown.row_count(), 1, "{query}");
            assert_eq!(shown.row_data(0).unwrap().source_index, expected, "{query}");
        }
        let movie = MovieSuggestion {
            title: "Café 2x5 (2020)".into(),
            ..Default::default()
        };
        assert!(ReviewSearch::new("2x5", "", &all).matches(&movie));
        assert!(ReviewSearch::new("Café 2x5", "", &all).matches(&movie));
    }

    #[test]
    fn filters_keep_the_source_order_and_track_live_selections() {
        let item = |index, television, selected| MovieSuggestion {
            file: format!("Item {index}.mkv").into(),
            source_index: index,
            television,
            selected,
            ..Default::default()
        };
        let all = ModelRc::new(VecModel::from(vec![
            item(0, false, true),
            item(1, true, true),
            item(2, true, false),
            item(3, true, true),
        ]));
        let ids =
            |m: &ModelRc<MovieSuggestion>| m.iter().map(|row| row.source_index).collect::<Vec<_>>();
        for (view, query, expected, hidden) in [
            (0, " ", vec![0, 1, 2, 3], 0),
            (1, "", vec![0], 2),
            (2, "", vec![1, 2, 3], 1),
            (3, "item 3", vec![3], 2),
            (3, "2x50", vec![], 3),
            (2, "02x05", vec![], 3),
            (0, "S2E5", vec![], 3),
            (2, "Item 1", vec![1], 2),
            (0, "Item 1.mkv", vec![1], 2),
            (1, "missing", vec![], 3),
        ] {
            let (shown, count) = filtered_rows(all.clone(), view, query, 3, "");
            assert_eq!(ids(&shown), expected);
            assert_eq!(count, hidden);
        }
        let (picks, hidden) = filtered_rows(all.clone(), 3, "", 3, "");
        assert_eq!(hidden, 0);
        assert_eq!(ids(&picks), [0, 1, 3]);
        let mut episode = picks.row_data(1).unwrap();
        episode.selected = false;
        all.set_row_data(episode.source_index as usize, episode);
        assert_eq!(ids(&picks), [0, 3]);
        assert_eq!(all.row_count(), 4);
        assert!(all.row_data(3).unwrap().selected);
        let (none, hidden) = filtered_rows(all, 3, "Item 1", 2, "");
        assert_eq!((none.row_count(), hidden), (0, 2));
    }

    #[test]
    fn ordinary_review_rows_cannot_approve_a_changed_match_for_the_same_file() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, _, catalog, _, _) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        let review = || {
            Review::new(
                1,
                &catalog,
                &BTreeMap::new(),
                found.movies.clone(),
                found.television.clone(),
            )
        };
        let mut rows: Vec<_> = review().proposals.iter().map(Proposal::row).collect();
        assert_eq!(rows.len(), 2);
        for (i, row) in rows.iter_mut().enumerate() {
            assert!(!row.alternative);
            row.source_index = i as i32;
            row.selected = true;
        }
        let approve = |rows: Vec<MovieSuggestion>| {
            review().selected(&ModelRc::new(VecModel::from(rows))).len()
        };
        assert_eq!(approve(rows.clone()), 2);
        for i in 0..rows.len() {
            let mut wrong = rows.clone();
            wrong[i].detail = "tt9999999".into();
            assert_eq!(approve(wrong), 0);
            let mut wrong = rows.clone();
            wrong[i].title = "A Different Title (1995)".into();
            assert_eq!(approve(wrong), 0);
            let mut wrong = rows.clone();
            wrong[i].source_index = 1 - i as i32;
            assert_eq!(approve(wrong), 0);
        }
    }

    #[test]
    fn review_does_not_apply_selection_from_a_different_file_at_the_same_index() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let (root, _, catalog, _, _) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        let review = Review::new(
            1,
            &catalog,
            &BTreeMap::new(),
            found.movies,
            found.television,
        );
        let mut rows: Vec<_> = review.proposals.iter().map(Proposal::row).collect();
        rows[1].selected = true;
        rows.swap(0, 1);
        assert!(
            review
                .selected(&ModelRc::new(VecModel::from(rows)))
                .is_empty()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn large_review_search_keeps_live_ticks_and_invalidates_initial_text_hits() {
        resources::worker_limit();
        let end = parallel::ROW_BATCH as i32 + 37;
        let all = ModelRc::new(VecModel::from(
            (0..end)
                .map(|i| {
                    let title = if i % 2 == 0 {
                        "Northern Lights"
                    } else {
                        "Shore"
                    };
                    MovieSuggestion {
                        source_index: i,
                        title: title.into(),
                        show_title: title.into(),
                        file: format!("File-{i}.mkv").into(),
                        television: i % 4 == 0,
                        selected: i % 3 == 0,
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>(),
        ));
        let total = (0..end).filter(|i| i % 3 == 0).count() as i32;
        let (picks, hidden) = filtered_rows(all.clone(), 3, "northern", total, "");
        let ids = || picks.iter().map(|row| row.source_index).collect::<Vec<_>>();
        let mut expected = (0..end).filter(|i| i % 6 == 0).collect::<Vec<_>>();
        assert_eq!(ids(), expected);
        assert_eq!(hidden, total - expected.len() as i32);

        // Both a changed tick and changed text must update the *existing* filter.
        let mut first = all.row_data(0).unwrap();
        first.selected = false;
        all.set_row_data(0, first);
        expected.remove(0);
        let mut third = all.row_data(3).unwrap();
        third.title = "Northern Lights".into();
        all.set_row_data(3, third);
        expected.insert(0, 3);
        let last = expected.pop().unwrap() as usize;
        let mut changed = all.row_data(last).unwrap();
        changed.title = "Shore".into();
        changed.show_title = "Shore".into();
        all.set_row_data(last, changed);
        assert_eq!(ids(), expected);

        // Invalid indices must never borrow another row's search result.
        let mut stale = all.row_data(3).unwrap();
        stale.source_index = 1;
        all.set_row_data(3, stale);
        let (shown, _) = filtered_rows(all, 3, "northern", total - 1, "");
        assert_eq!(shown.row_data(0).unwrap().file, "File-3.mkv");
    }

    #[test]
    fn large_review_validates_all_batches_before_accepting_a_late_claim() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        resources::worker_limit();
        let (root, _, mut catalog, _, _) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        let mut conflict = found.television[0].accepted(&catalog, 111).unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut conflict {
            *episode_number += 1;
        }
        let mut movies = Vec::new();
        let mut tv = Vec::new();
        for i in (0..517).rev() {
            let mut film = found.movies[0].clone();
            film.key = format!("film-{i:04}.mkv");
            catalog
                .entries
                .insert(film.key.clone(), film.before.clone());
            movies.push(film);
            let mut episode = found.television[0].clone();
            episode.key = format!("copy-{i:04}.mkv");
            catalog
                .entries
                .insert(episode.key.clone(), episode.before.clone());
            tv.push(episode);
        }
        let review = Review::new(1, &catalog, &BTreeMap::new(), movies, tv);
        let mut rows = parallel::map(&review.proposals, Proposal::row);
        assert_eq!(rows.len(), 1034);
        assert_eq!(rows[0].file, "film-0516.mkv");
        assert_eq!(rows[517].file, "copy-0000.mkv");
        assert_eq!(rows[1033].file, "copy-0516.mkv");
        for (i, row) in rows.iter_mut().enumerate() {
            row.source_index = i as i32;
            row.selected = true;
        }
        let selected = review.selected(&ModelRc::new(VecModel::from(rows)));
        assert_eq!(selected.len(), 1034);
        catalog
            .entries
            .get_mut("film-0004.mkv")
            .unwrap()
            .set_watched(true);
        let hidden = BTreeMap::from([("late.mkv".to_owned(), conflict)]);
        let approved = validated(&catalog, &hidden, selected, 112);
        let expected = (0..517)
            .rev()
            .filter(|i| *i != 4)
            .map(|i| format!("film-{i:04}.mkv"))
            .collect::<Vec<_>>();
        assert_eq!(
            approved.iter().map(|(p, _)| p.key()).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn review_approval_rejects_late_edits_and_duplicate_ticks_across_batches() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        resources::worker_limit();
        let (root, _, catalog, _, _) = mixed_fixture("Old Ink");
        let found = search_in(
            &catalog,
            SearchScope::Unmatched,
            110,
            &AtomicBool::new(false),
            &root,
        )
        .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        let review = |duplicate: bool| Review {
            generation: 1,
            proposals: (0..1051)
                .map(|i| {
                    let mut film = found.movies[0].clone();
                    let file = if duplicate && i == 1050 { 0 } else { i };
                    film.key = format!("Film-{file:05}.mkv");
                    Proposal::Movie(film)
                })
                .collect(),
        };
        let selected = |review: Review, edit: Option<usize>| {
            let rows = review
                .proposals
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let mut row = p.row();
                    row.source_index = i as i32;
                    row.selected = i % 2 == 0;
                    if Some(i) == edit {
                        row.detail = "Changed after review".into();
                    }
                    row
                })
                .collect::<Vec<_>>();
            review.selected(&ModelRc::new(VecModel::from(rows)))
        };
        assert!(selected(review(true), None).is_empty());
        for n in [0, 1022, 1024, 1050] {
            assert!(selected(review(false), Some(n)).is_empty());
        }
        let picks = selected(review(false), Some(1023));
        assert_eq!(picks.len(), 526);
        assert!(
            picks
                .iter()
                .enumerate()
                .all(|(i, p)| p.key() == format!("Film-{:05}.mkv", 2 * i))
        );
    }

    #[test]
    fn clearing_selected_results_preserves_hidden_ticks_and_the_original_selection() {
        let all = ModelRc::new(VecModel::from(
            (0..10_000)
                .map(|source_index| MovieSuggestion {
                    file: format!("File-{source_index}.mkv").into(),
                    title: if source_index % 2 == 0 {
                        "North"
                    } else {
                        "West"
                    }
                    .into(),
                    source_index,
                    television: source_index > 0,
                    selected: source_index % 3 == 0,
                    show_title: if source_index % 2 == 0 {
                        "North"
                    } else {
                        "West"
                    }
                    .into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        ));
        let count = |rows: &ModelRc<MovieSuggestion>| rows.iter().filter(|r| r.selected).count();
        assert_eq!(count(&all), 3334);
        let (visible, hidden) = filtered_rows(all.clone(), 2, "North", 3334, "");
        assert_eq!((visible.row_count(), hidden), (4999, 1668));
        let next = revise_shown(&all, &visible, true).unwrap();
        assert_eq!(count(&next), 6667);
        let (picked, hidden) = filtered_rows(next.clone(), 3, "North", 6667, "");
        assert_eq!((picked.row_count(), hidden), (5000, 1667));
        let cleared = revise_shown(&next, &picked, false).unwrap();
        assert_eq!(count(&cleared), 1667);
        for (index, row) in cleared.iter().enumerate() {
            assert_eq!(row.selected, index % 2 == 1 && index % 3 == 0);
            assert_eq!(row.source_index as usize, index);
            assert_eq!(row.file, format!("File-{index}.mkv"));
        }
        // The old model is the undo snapshot. It is unaffected by either change.
        assert_eq!(count(&next), 6667);
        assert_eq!(count(&all), 3334);
    }

    #[test]
    fn bulk_actions_ignore_empty_unchanged_and_stale_projections() {
        let row = |source_index| MovieSuggestion {
            file: format!("File-{source_index}.mkv").into(),
            source_index,
            ..Default::default()
        };
        let rows = ModelRc::new(VecModel::from(vec![row(0), row(1)]));
        assert!(revise_shown(&rows, &rows, false).is_none());
        assert!(revise_shown(&rows, &ModelRc::default(), true).is_none());
        for last in [
            row(-1),
            row(2),
            MovieSuggestion {
                file: "wrong.mkv".into(),
                ..row(1)
            },
            MovieSuggestion {
                reason: "Check year".into(),
                ..row(1)
            },
            MovieSuggestion {
                episode_title: "A stale episode title".into(),
                ..row(1)
            },
            MovieSuggestion {
                selected: true,
                ..row(1)
            },
        ] {
            let projection = ModelRc::new(VecModel::from(vec![row(0), last]));
            assert!(revise_shown(&rows, &projection, true).is_none());
            assert!(!rows.iter().any(|r| r.selected));
        }
        let next = revise_shown(&rows, &rows, true).unwrap();
        assert!(next.iter().all(|r| r.selected));
        assert!(revise_shown(&next, &next, true).is_none());
    }

    #[test]
    fn find_unmatched_alternatives_choose_one_across_filters_and_verify_the_chosen_id() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        let (root, drive, catalog, film, _) = mixed_fixture("Old Ink");
        write_review_fixture(
            &root,
            "title.basics.tsv.gz",
            "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n\
            tt9800043100\tmovie\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t88\tDrama\n\
            tt9800043101\tmovie\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t88\tComedy\n",
        );
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Unmatched, 110, &cancel, &root).unwrap();
        let review = || {
            Review::new(
                1,
                &catalog,
                &BTreeMap::new(),
                found.movies.clone(),
                Vec::new(),
            )
        };
        let rows = review()
            .proposals
            .iter()
            .map(Proposal::row)
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.alternative && r.file == film));
        assert!(review_summary(&rows, 1, "").contains("1 of 1 file."));
        install_rows(&ui, rows);
        let pick = |term: &str| {
            ui.global::<ReviewData>().invoke_filter_rows(1, term.into());
            let visible = ui.global::<ReviewData>().get_rows();
            assert_eq!(visible.row_count(), 1);
            assert!(!ui.global::<ReviewData>().get_bulk_available());
            ui.global::<ReviewData>().invoke_select_rows(true);
            assert!(!visible.row_data(0).unwrap().selected);
            ui.global::<ReviewData>()
                .invoke_toggle(visible.row_data(0).unwrap().source_index);
            assert_eq!(ui.global::<ReviewData>().get_selected_count(), 1);
            assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 0);
            assert_eq!(ui.global::<ReviewData>().get_selected_tv(), 0);
            assert!(
                ui.global::<ReviewData>()
                    .get_rows()
                    .row_data(0)
                    .unwrap()
                    .selected
            );
        };
        pick("Drama");
        ui.global::<ReviewData>()
            .invoke_filter_rows(1, "Comedy".into());
        assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 1);
        pick("Comedy");
        ui.global::<ReviewData>().invoke_filter_rows(3, "".into());
        assert_eq!(ui.global::<ReviewData>().get_rows().row_count(), 1);
        let chosen = ui.global::<ReviewData>().get_rows().row_data(0).unwrap();
        assert!(chosen.detail.contains("Comedy"));
        ui.global::<ReviewData>().invoke_select_rows(false);
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 0);
        ui.global::<ReviewData>().invoke_undo();
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 1);
        let selected = review().selected(&ui.global::<ReviewData>().get_suggestions());
        let checked = verify(&root, &drive, selected, &cancel).unwrap();
        assert_eq!(checked.len(), 1);
        let accepted = checked[0].accepted(&catalog, 111).unwrap();
        assert_eq!(accepted.title_imdb_id(), "tt9800043101");
        assert_eq!(accepted.details().genre, "Comedy");
        let mut duplicate: Vec<_> = ui.global::<ReviewData>().get_suggestions().iter().collect();
        for row in &mut duplicate {
            row.selected = true;
        }
        assert!(
            review()
                .selected(&ModelRc::new(VecModel::from(duplicate)))
                .is_empty()
        );
        let mut stale = ui
            .global::<ReviewData>()
            .get_suggestions()
            .iter()
            .collect::<Vec<_>>();
        let other = stale.iter().find(|r| !r.selected).unwrap().detail.clone();
        stale[chosen.source_index as usize].detail = other;
        assert!(
            review()
                .selected(&ModelRc::new(VecModel::from(stale)))
                .is_empty()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn find_unmatched_select_shown_skips_even_one_possible_match_and_keeps_its_manual_tick() {
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        install_rows(
            &ui,
            vec![
                MovieSuggestion {
                    file: "Likely.mkv".into(),
                    alternative: true,
                    ..Default::default()
                },
                MovieSuggestion {
                    file: "Known.mkv".into(),
                    ..Default::default()
                },
            ],
        );
        assert!(ui.global::<ReviewData>().get_bulk_available());
        ui.global::<ReviewData>().invoke_select_rows(true);
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 1);
        assert!(
            !ui.global::<ReviewData>()
                .get_suggestions()
                .row_data(0)
                .unwrap()
                .selected
        );
        assert!(
            ui.global::<ReviewData>()
                .get_suggestions()
                .row_data(1)
                .unwrap()
                .selected
        );
        assert!(!ui.global::<ReviewData>().get_bulk_available());
        ui.global::<ReviewData>().invoke_toggle(0);
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 2);
        ui.global::<ReviewData>().invoke_toggle(1);
        assert!(ui.global::<ReviewData>().get_bulk_available());
        ui.global::<ReviewData>().invoke_select_rows(true);
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 2);
        assert!(!ui.global::<ReviewData>().get_bulk_available());
    }

    #[test]
    fn combined_review_requires_a_choice_between_series_and_rechecks_the_episode() {
        use crate::Core::imdb_data::{SearchScope, search_in};
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        let (root, drive, catalog, film, episode) = mixed_fixture("Old Ink");
        write_review_fixture(
            &root,
            "title.basics.tsv.gz",
            "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n\
            tt9800043100\tmovie\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t88\tDrama\n\
            tt9800043200\ttvSeries\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t42\tDrama\n\
            tt9800043202\ttvEpisode\tOld Ink\tOld Ink\t0\t2017\t\\N\t42\tDrama\n\
            tt9800043300\ttvSeries\tLichen Atlas\tLichen Atlas\t0\t2017\t\\N\t42\tComedy\n\
            tt9800043302\ttvEpisode\tNew Paper\tNew Paper\t0\t2017\t\\N\t42\tComedy\n",
        );
        write_review_fixture(
            &root,
            "title.episode.tsv.gz",
            "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n\
            tt9800043202\ttt9800043200\t1\t2\n\
            tt9800043302\ttt9800043300\t1\t2\n",
        );
        let cancel = AtomicBool::new(false);
        let found = search_in(&catalog, SearchScope::Both, 110, &cancel, &root).unwrap();
        let review = || {
            Review::new(
                1,
                &catalog,
                &BTreeMap::new(),
                found.movies.clone(),
                found.television.clone(),
            )
        };
        let rows: Vec<_> = review().proposals.iter().map(Proposal::row).collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].file, film);
        assert!(
            rows[1..]
                .iter()
                .all(|r| r.television && r.alternative && r.file == episode)
        );
        assert!(review_summary(&rows, 2, "").contains("2 of 2 files."));
        install_rows(&ui, rows);
        ui.global::<ReviewData>().invoke_select_rows(true);
        assert_eq!(ui.global::<ReviewData>().get_selected_count(), 1);
        assert_eq!(ui.global::<ReviewData>().get_selected_tv(), 0);
        for term in ["Old Ink", "New Paper"] {
            ui.global::<ReviewData>().invoke_filter_rows(2, term.into());
            assert_eq!(ui.global::<ReviewData>().get_rows().row_count(), 1);
            assert!(!ui.global::<ReviewData>().get_bulk_available());
            ui.global::<ReviewData>().invoke_toggle(
                ui.global::<ReviewData>()
                    .get_rows()
                    .row_data(0)
                    .unwrap()
                    .source_index,
            );
            assert_eq!(ui.global::<ReviewData>().get_selected_count(), 2);
            assert_eq!(ui.global::<ReviewData>().get_selected_tv(), 1);
            assert_eq!(ui.global::<ReviewData>().get_hidden_count(), 1);
        }
        ui.global::<ReviewData>().invoke_filter_rows(3, "".into());
        assert_eq!(ui.global::<ReviewData>().get_rows().row_count(), 2);
        let chosen = ui.global::<ReviewData>().get_rows().row_data(1).unwrap();
        assert_eq!(chosen.episode_title, "New Paper");
        let mut stale: Vec<_> = ui.global::<ReviewData>().get_suggestions().iter().collect();
        stale[chosen.source_index as usize].show_title = "Other Series".into();
        assert!(
            review()
                .selected(&ModelRc::new(VecModel::from(stale)))
                .is_empty()
        );
        let selected = review().selected(&ui.global::<ReviewData>().get_suggestions());
        let checked = verify(&root, &drive, selected, &cancel).unwrap();
        assert_eq!(checked.len(), 2);
        let tv = checked.iter().find(|p| p.key() == episode).unwrap();
        let accepted = tv.accepted(&catalog, 111).unwrap();
        assert_eq!(accepted.title_imdb_id(), "tt9800043302");
        assert_eq!(accepted.series_imdb_id(), "tt9800043300");
        std::fs::remove_dir_all(root).unwrap();
    }
}
