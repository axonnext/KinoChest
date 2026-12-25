//! Fix Match: searching the services and applying the title chosen to a video or a whole show.
use super::{
    AppState, DetailsData, MainWindow, RematchCandidateItem, RematchData, SeriesData, app,
    details::refresh_after_matches,
    metadata::{MetadataRefresh, refresh_metadata},
    saving::{keep_open_after_skips, save_record_edits},
    scan::schedule_pending_rescan,
    selection::ViewSelection,
    set_status,
};
use crate::Core::{
    background::{self, Kind::Interactive},
    merge::{self, RecordEdits},
    rematch::{
        self,
        services::{
            Chosen, FixMatchServices, FoundCandidates, match_choice, rematch_status,
            search_in_order, search_services,
        },
    },
    tmdb::TmdbToken,
    tvdb::TvdbCredentials,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// What Fix Match is open for, and the matches being looked up.
#[derive(Default)]
pub(super) struct RematchState {
    pub(super) selection: Option<rematch::Selection>,
    pub(super) revisions: HashMap<String, u64>,
    next_revision: u64,
    /// Bumped per Fix Match search; only the latest search may fill the candidate list.
    pub(super) search_generation: u64,
}

pub(super) fn register(ui: &MainWindow) {
    let page = ui.global::<RematchData>();
    page.on_capture(|key| {
        let rc = app();
        let mut st = rc.borrow_mut();
        st.rematch.selection = Some(rematch::Selection::capture(&st.catalog, key.as_str()));
    });
    let weak = ui.as_weak();
    page.on_search(move |query, year| {
        if let Some(ui) = weak.upgrade() {
            search(&ui, query.to_string(), year.trim().to_string());
        }
    });
    let weak = ui.as_weak();
    page.on_apply(move |record_key, chosen| {
        weak.upgrade()
            .is_some_and(|ui| apply(&ui, record_key.as_str(), chosen.as_str()))
    });
}

/// What a search was started for. Its matches fill the list only while all of it still holds.
struct Search {
    library: u64,
    session: i32,
    generation: u64,
    record_key: String,
}

impl Search {
    fn is_current(&self, ui: &MainWindow, st: &AppState) -> bool {
        let page = ui.global::<RematchData>();
        st.catalog_generation == self.library
            && page.get_session() == self.session
            && st.rematch.search_generation == self.generation
            && page.get_shown()
            && page.get_record_key().as_str() == self.record_key
    }
}

/// Searches the services that know this kind of title, in order (TVDb, TMDB, then OMDb for an
/// episode; TMDB, then OMDb for a movie), until one has matches. Only the newest search for the
/// record still shown may fill the list.
fn search(ui: &MainWindow, query: String, year: String) {
    let page = ui.global::<RematchData>();
    let record_key = page.get_record_key().to_string();
    let session = page.get_session();
    let (services, is_episode, started, cancel) = {
        let rc = app();
        let mut st = rc.borrow_mut();
        st.rematch.search_generation += 1;
        // An episode, or (by a series' cover key) a whole show: shows are searched.
        let is_episode = match st.catalog.entries.get(&record_key) {
            Some(record) => record.episode_numbers().is_some(),
            None => rematch::targets(&st.catalog, &record_key).whole_show,
        };
        let started = Search {
            library: st.catalog_generation,
            session,
            generation: st.rematch.search_generation,
            record_key,
        };
        (
            search_services(&st.config, is_episode),
            is_episode,
            started,
            st.metadata.cancel.clone(),
        )
    };
    page.set_candidates(ModelRc::new(VecModel::from(
        Vec::<RematchCandidateItem>::new(),
    )));
    let Some(first) = services.first() else {
        page.set_status(
            if is_episode {
                "Enter a TMDB token, or a TVDb or OMDb API key, in Settings first."
            } else {
                "Enter a TMDB token or an OMDb API key in Settings first."
            }
            .into(),
        );
        return;
    };
    page.set_status(format!("Searching {}…", first.name()).into());
    let weak = ui.as_weak();
    let worker = background::submit(Interactive, move || {
        let (query, year) = lookup_parts(&query, &year);
        let outcome = search_in_order(services, query, year, cancel);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let st = rc.borrow();
            if started.is_current(&ui, &st) {
                show_candidates(&ui, outcome);
            }
        });
    });
    if let Err(err) = worker {
        page.set_status(format!("Could not start the search. {err}").into());
    }
}

fn show_candidates(ui: &MainWindow, outcome: Result<FoundCandidates, String>) {
    let page = ui.global::<RematchData>();
    match outcome {
        Ok(found) => {
            page.set_status(rematch_status(&found).into());
            let items: Vec<RematchCandidateItem> = found
                .items
                .into_iter()
                .map(|(id, label)| RematchCandidateItem {
                    imdb_id: id.into(),
                    label: label.into(),
                })
                .collect();
            page.set_candidates(ModelRc::new(VecModel::from(items)));
        }
        Err(err) => page.set_status(format!("Search failed: {err}").into()),
    }
}

/// A Fix Match under way. What it finds is saved only into the library it was started for.
struct Fix {
    revision: u64,
    generation: u64,
    folder: PathBuf,
    root_id: String,
    cancel: Arc<AtomicBool>,
    whole_show: bool,
    /// How many videos it is for.
    total: usize,
    /// The Fix Match session, the episode highlighted and the one being corrected, when it was
    /// opened from a row of a show's page.
    origin: Option<(i32, SharedString, String)>,
}

impl Fix {
    fn is_current(&self, st: &AppState) -> bool {
        st.catalog_generation == self.generation && !self.cancel.load(Ordering::Relaxed)
    }
}

/// The open library and what the dialog was opened for, if the catalogue still has exactly that.
fn reviewed(st: &AppState, record_key: &str) -> Result<(PathBuf, rematch::Selection), String> {
    let Some(folder) = st.catalog_folder.clone() else {
        return Err("The library is closed. Reopen it and choose the file again.".into());
    };
    let selection = rematch::Selection::capture(&st.catalog, record_key);
    if st.rematch.selection.as_ref() != Some(&selection) {
        return Err(
            "The video or episode list changed. Close Fix Match and open it again to review the file."
                .into(),
        );
    }
    let targets = &selection.targets;
    if targets.keys.is_empty() {
        return Err(rematch::outcome_message(0, 0, None, targets.whole_show, 0));
    }
    Ok((folder, selection))
}

/// Applies a title chosen on TMDB (`tmdb:movie/603`, `tmdb:tv/1396`, or a page address on
/// themoviedb.org), a show chosen on TVDb (`tvdb:81189`, a show's page address, or the number), or
/// an IMDb ID (movie, series, or episode) to one entry; or, from a series' context menu (by its
/// cover key), a show to every episode of the show. Returns whether it started, which closes the
/// dialog.
fn apply(ui: &MainWindow, record_key: &str, chosen: &str) -> bool {
    let page = ui.global::<RematchData>();
    let refuse = |why: String| {
        page.set_input_error(why.into());
        false
    };
    let rc = app();
    let (folder, selection) = match reviewed(&rc.borrow(), record_key) {
        Ok(found) => found,
        Err(why) => return refuse(why),
    };
    let (api_key, tvdb, tmdb) = {
        let st = rc.borrow();
        (
            st.config.omdb_api_key.clone(),
            TvdbCredentials::new(&st.config.tvdb_api_key, &st.config.tvdb_pin),
            TmdbToken::new(&st.config.tmdb_read_access_token),
        )
    };
    let whole_show = selection.targets.whole_show;
    let has_omdb = !api_key.trim().is_empty();
    let pick = match match_choice(chosen, whole_show, has_omdb, tvdb.is_set(), tmdb.is_set()) {
        Ok(pick) => pick,
        Err(why) => return refuse(why),
    };
    let (targets, expected) = selection.into_work();
    let total = targets.keys.len();
    // A direct row action has no Episode Info page underneath it.
    // Remember where the user was when starting the correction.
    let series = ui.global::<SeriesData>();
    let from_row = !whole_show
        && series.get_state().visible
        && !ui.global::<DetailsData>().get_state().visible;
    let origin = from_row.then(|| {
        (
            page.get_session(),
            series.get_selected_file(),
            record_key.to_owned(),
        )
    });
    let to = if whole_show && total > 1 {
        format!(" to all {total} episodes")
    } else {
        String::new()
    };
    let applying = match &pick {
        Chosen::Tmdb(title) => format!("Applying TMDB {title}{to}…"),
        Chosen::Tvdb(show) => format!("Applying TVDb show {show}{to}…"),
        Chosen::Imdb(id) => format!("Applying IMDb ID {id}{to}…"),
    };
    let fix = {
        let mut st = rc.borrow_mut();
        st.rematch.next_revision += 1;
        let revision = st.rematch.next_revision;
        for key in &targets.keys {
            st.rematch.revisions.insert(key.clone(), revision);
        }
        Fix {
            revision,
            generation: st.catalog_generation,
            folder,
            root_id: st.catalog.root_identity.clone(),
            cancel: st.metadata.cancel.clone(),
            whole_show,
            total,
            origin,
        }
    };
    let revision = fix.revision;
    let weak = ui.as_weak();
    let worker = background::submit(Interactive, move || {
        if fix.cancel.load(Ordering::Relaxed) {
            return;
        }
        let mut services = FixMatchServices::new(api_key, tvdb, tmdb, fix.cancel.clone());
        let pick = if whole_show {
            services.series_choice(pick)
        } else {
            Ok(pick)
        };
        let pick = match pick {
            Ok(pick) => pick,
            Err(error) => {
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let rc = app();
                    let mut st = rc.borrow_mut();
                    if fix.is_current(&st) {
                        finish_rematch(&ui, &mut st, fix.revision, 0, error);
                    }
                });
                return;
            }
        };
        let imdb_id = match &pick {
            Chosen::Imdb(id) => Some(id.as_str()),
            _ => None,
        };
        let Some(results) = rematch::resolve_selection(
            &fix.folder,
            &fix.root_id,
            targets,
            &expected,
            imdb_id,
            &fix.cancel,
            |path, parsed, stamp| services.apply(&pick, path, parsed, stamp),
        ) else {
            return;
        };
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                install(&ui, fix, results, &expected);
            }
        });
    });
    if let Err(err) = worker {
        release_rematch(&mut rc.borrow_mut().rematch.revisions, revision);
        return refuse(format!("Could not start Fix Match. {err}"));
    }
    rc.borrow_mut().rematch.selection = None;
    set_status(ui, applying);
    true
}

/// Puts the records found into the catalogue, except for a video that was deleted, changed, or sent
/// to another Fix Match meanwhile.
fn install(
    ui: &MainWindow,
    fix: Fix,
    results: Vec<rematch::MatchResult>,
    expected: &HashMap<String, rematch::SelectedFile>,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if !fix.is_current(&st) || st.catalog_folder.as_deref() != Some(fix.folder.as_path()) {
        return;
    }
    if st.catalog.root_identity != fix.root_id {
        let message = "The library drive changed. Review the files and open Fix Match again.";
        finish_rematch(ui, &mut st, fix.revision, 0, message.into());
        return;
    }
    let mut selection = ViewSelection::open(ui, &st);
    if let Some((session, selected, key)) = &fix.origin
        && *session == ui.global::<RematchData>().get_session()
        && *selected == ui.global::<SeriesData>().get_selected_file()
        && ui.get_dialog_layer() == 1
        && st.series.index.borrow().contains_key(key)
    {
        selection.follow_episode_row(ui, &st.catalog, key);
    }
    let shelves = merge::series_shelves(&st.catalog);
    let mut edits = RecordEdits::default();
    let (mut updated, mut failed) = (0, 0);
    let mut first_error = None;
    for (key, outcome) in results {
        if st.rematch.revisions.get(&key) != Some(&fix.revision) {
            continue;
        }
        match outcome {
            Ok(mut record) => {
                // A video deleted meanwhile stays deleted.
                let Some(current) = st.catalog.entries.get(&key) else {
                    continue;
                };
                if !rematch::same_file(expected[&key].fingerprint, *current.fingerprint())
                    || !rematch::same_file(*current.fingerprint(), *record.fingerprint())
                {
                    failed += 1;
                    first_error
                        .get_or_insert_with(|| "The video changed. Rescan it first.".to_string());
                    continue;
                }
                merge::keep_live_choices(&mut record, current);
                if *current != record {
                    edits.note(&key, current, &record);
                    st.catalog.entries.insert(key, record);
                }
                updated += 1;
            }
            Err(err) => {
                failed += 1;
                first_error.get_or_insert(err);
            }
        }
    }
    if !edits.keys.is_empty() {
        let state = &mut *st;
        edits.keys.extend(merge::apply_series_shelves(
            &mut state.catalog,
            &shelves,
            &state.hidden_extras,
        ));
        save_record_edits(ui, &mut st, &mut edits, false);
        refresh_after_matches(ui, &mut st, selection);
        refresh_metadata(ui, &mut st, MetadataRefresh::Library);
    }
    let error = first_error.as_deref();
    let message = rematch::outcome_message(updated, failed, error, fix.whole_show, fix.total);
    finish_rematch(ui, &mut st, fix.revision, updated, message);
}

// Superseded episodes belong to the newer request. A rejected show
// can stop at the first episode, so include unvisited targets too.
fn release_rematch(revisions: &mut HashMap<String, u64>, revision: u64) -> usize {
    let before = revisions.len();
    revisions.retain(|_, value| *value != revision);
    before - revisions.len()
}

fn finish_rematch(
    ui: &MainWindow,
    st: &mut AppState,
    revision: u64,
    updated: usize,
    message: String,
) {
    let pending = release_rematch(&mut st.rematch.revisions, revision);
    let interrupted = st.saving.close_when_saved && updated < pending;
    keep_open_after_skips(ui, st, pending, updated);
    if st.rematch.next_revision == revision || interrupted {
        if st.scan.again && st.scan.watch_generation.is_some() {
            st.notices.push(message.clone());
        }
        set_status(ui, message);
    }
    schedule_pending_rescan(ui, st);
}

// A date must be a complete suffix. "1917", "2001: A Space Odyssey"
// and parenthesised editions are part of the title, never a year field.
pub(super) fn dated_parts(text: &str) -> Option<(&str, &str, Option<&str>)> {
    let text = text.trim();
    let (name, dates) = text
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .or_else(|| text.strip_suffix(']').and_then(|s| s.rsplit_once(" [")))?;
    let name = name.trim_end();
    let valid = |year: &str| crate::Core::shelf::first_year(year) == Some(year);
    let (start, end) = match dates.split_once(['-', '–', '—']) {
        Some((start, end)) => (start.trim(), Some(end.trim())),
        None => (dates.trim(), None),
    };
    if name.is_empty()
        || !valid(start)
        || end.is_some_and(|s| !s.eq_ignore_ascii_case("present") && (!valid(s) || s < start))
    {
        return None;
    }
    Some((name, start, end))
}

fn lookup_parts<'a>(query: &'a str, year: &'a str) -> (&'a str, Option<&'a str>) {
    let (query, year) = (query.trim(), year.trim());
    // Keep a different year in the name when the user explicitly entered
    // the release date. Providers take only the start year of a series.
    if let Some((name, start, _)) = dated_parts(query)
        && (year.is_empty() || year == start)
    {
        return (name, Some(start));
    }
    (query, (!year.is_empty()).then_some(year))
}

#[test]
fn fix_match_separates_a_pasted_date_without_overriding_the_year_field() {
    assert_eq!(lookup_parts(" River [2004] ", ""), ("River", Some("2004")));
    assert_eq!(
        lookup_parts("River (2004–Present)", "2004"),
        ("River", Some("2004"))
    );
    assert_eq!(lookup_parts("1917 (2019)", ""), ("1917", Some("2019")));
    assert_eq!(
        lookup_parts("Kino (2004)", "2021"),
        ("Kino (2004)", Some("2021"))
    );
    for name in [
        "1917",
        "River [2004)",
        "River (2004–1990)",
        "River [Part 2]",
        "(2004)",
    ] {
        assert_eq!(lookup_parts(name, ""), (name, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interrupted_show_match_releases_only_its_own_unfinished_requests() {
        let mut jobs = HashMap::from([
            ("one".to_owned(), 2),
            ("two".into(), 1),
            ("three".into(), 1),
        ]);
        assert_eq!(release_rematch(&mut jobs, 1), 2);
        assert_eq!(release_rematch(&mut jobs, 1), 0);
        assert_eq!(jobs.get("one"), Some(&2));
        assert_eq!(release_rematch(&mut jobs, 2), 1);
        assert!(jobs.is_empty());
    }
}
