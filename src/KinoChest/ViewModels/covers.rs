//! The shelf's lines of covers and every poster the window shows. Posters are fetched and decoded by
//! the poster workers; only finished pictures reach this thread.
use super::{
    AppState, BrowseData, CoversData, DetailsData, MainWindow, SeriesData, ShelfCover,
    ShelfMetrics, ShelfRow, app, refresh, saving::save_record_edits, with_state_later,
};
use crate::Core::{
    merge::RecordEdits,
    models::PosterKind,
    posters::{
        PosterKeys, PosterLru, PosterOutcome, PosterRequest, PosterService, poster_identity,
    },
    shelf::{self, Scope, ShelfView},
};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(super) mod layout;
use layout::{CoverSlot, cover_label, layout_shelf};

/// Decoded posters kept in memory, at most this many bytes: about a thousand covers at
/// 120 × 180 pixels, or 280 on a display scaled to 200 %.
const POSTER_MEMORY: usize = 96 * 1024 * 1024;

/// Poster URLs looked up on OMDb are written to the catalog in batches, at most this often.
const POSTER_SAVE_DELAY: Duration = Duration::from_secs(3);

/// A heading can be collapsed in Unmatched without hiding matches in
/// a search. Edits replace the search, but sorting and redraws keep it.
#[derive(Default)]
pub(super) struct FoldedSections {
    unmatched: HashSet<String>,
    search: HashSet<String>,
}

impl FoldedSections {
    pub(super) fn change_query(&mut self, previous: &str, next: &str) {
        if previous.trim() != next.trim() {
            self.search.clear();
        }
    }

    fn for_scope(&mut self, scope: &Scope) -> &mut HashSet<String> {
        if *scope == Scope::Everything {
            &mut self.search
        } else {
            &mut self.unmatched
        }
    }
}

/// The shelf view as laid out on screen (see `Core::shelf` and [`layout_shelf`]). Empty while the
/// list is shown.
pub(super) struct ShelfState {
    /// The covers for the current view, search and sort.
    pub(super) view: ShelfView,
    /// Covers per line, from the shelf list's width.
    columns: usize,
    /// Bumped by every layout. Covers report it when they come into view, so a report from an
    /// older layout is ignored.
    build: i32,
    /// The ListView's model, one entry per line of covers. Refilled in place, never replaced.
    pub(super) lines: Rc<VecModel<ShelfRow>>,
    /// Each line's covers, for updating a single cover in place.
    line_covers: Vec<Rc<VecModel<ShelfCover>>>,
    /// Every cover on the shelves, by cover key.
    slots: HashMap<String, CoverSlot>,
    /// Cover keys by (resolved) poster identity.
    by_poster: HashMap<String, Vec<String>>,
    pub(super) folded: FoldedSections,
    /// The headings laid out: none for one genre (named above), each genre's for All under
    /// Movies or Television, sections' and genres' for a search and Unmatched.
    pub(super) headings: shelf::Headings,
}

impl ShelfState {
    /// Nothing laid out yet, with `columns` covers per line.
    pub(super) fn new(columns: usize) -> Self {
        Self {
            view: ShelfView::default(),
            columns,
            build: 0,
            lines: Rc::new(VecModel::default()),
            line_covers: Vec::new(),
            slots: HashMap::new(),
            by_poster: HashMap::new(),
            folded: FoldedSections::default(),
            headings: shelf::Headings::SectionsAndGenres,
        }
    }
}

/// Where an entry's or a series' poster comes from, and the poster if it is in memory.
pub(super) struct PosterInfo {
    /// A movie's poster or a show's.
    kind: PosterKind,
    url: String,
    imdb_id: String,
    /// The identity it is kept under (see [`resolve_poster`]); empty when there is no way to a
    /// poster at all.
    pub(super) identity: String,
    pub(super) image: Option<Image>,
}

/// The poster workers, and the pictures they delivered.
pub(super) struct PosterState {
    /// Poster workers. `None` only after shutdown.
    pub(super) service: Option<PosterService>,
    /// Decoded posters by poster identity, within [`POSTER_MEMORY`].
    cache: PosterLru<Image>,
    /// Physical dimensions of this cache, including the current display scale.
    pub(super) size: (u32, u32),
    /// Poster URLs found this session, by the identity they were asked for under (`imdb:<id>`):
    /// covers laid out before a lookup still name the IMDb ID.
    pub(super) alias: HashMap<String, String>,
    /// The keys the poster lookups use, shared with the workers.
    keys: Arc<Mutex<PosterKeys>>,
    /// Keep changed rows and their superseded URLs in the same save batch.
    pub(super) urls_unsaved: RecordEdits,
    /// Batches those writes ([`POSTER_SAVE_DELAY`]).
    pub(super) save_timer: slint::Timer,
}

impl PosterState {
    /// No posters in memory yet. They are kept at `size`, a cover's in pixels on this display.
    pub(super) fn new(
        service: PosterService,
        size: (u32, u32),
        keys: Arc<Mutex<PosterKeys>>,
    ) -> Self {
        Self {
            service: Some(service),
            cache: PosterLru::new(POSTER_MEMORY),
            size,
            alias: HashMap::new(),
            keys,
            urls_unsaved: RecordEdits::default(),
            save_timer: slint::Timer::default(),
        }
    }
}

pub(super) fn register(ui: &MainWindow) {
    // The shelf list's width fits another number of covers per line: lay the lines out again.
    {
        let weak = ui.as_weak();
        ui.global::<CoversData>()
            .on_columns_changed(move |columns: i32| {
                let Some(ui) = weak.upgrade() else { return };
                with_state_later(&ui, move |ui, st| {
                    let columns = usize::try_from(columns).unwrap_or(1).max(1);
                    if st.shelf.columns == columns {
                        return;
                    }
                    st.shelf.columns = columns;
                    if ui.global::<BrowseData>().get_showing_shelf()
                        && !st.shelf.view.sections.is_empty()
                    {
                        layout_shelf_lines(st);
                    }
                });
            });
    }

    // A cover came into view: show or fetch its poster.
    {
        let weak = ui.as_weak();
        ui.global::<CoversData>()
            .on_cover_shown(move |key: SharedString, build: i32| {
                let Some(ui) = weak.upgrade() else { return };
                with_state_later(&ui, move |ui, st| cover_shown(ui, st, key.as_str(), build));
            });
    }

    {
        let weak = ui.as_weak();
        ui.global::<CoversData>()
            .on_section_toggled(move |title: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                with_state_later(&ui, move |_ui, st| toggle_section(st, title.as_str()));
            });
    }
}

/// A section's heading on the shelf was clicked: folds it to its heading, or opens it again.
fn toggle_section(st: &mut AppState, title: &str) {
    if !matches!(st.browse.displayed.1, Scope::Everything | Scope::Unmatched)
        || !st
            .shelf
            .view
            .sections
            .iter()
            .any(|section| section.title == title)
    {
        return;
    }
    let folded = st.shelf.folded.for_scope(&st.browse.displayed.1);
    if !folded.remove(title) {
        folded.insert(title.to_owned());
    }
    layout_shelf_lines(st);
}

/// The identity posters are kept under: once a URL has been found for an IMDb ID, the URL.
fn resolve_poster(alias: &HashMap<String, String>, identity: String) -> String {
    match alias.get(&identity) {
        Some(url) => url.clone(),
        None => identity,
    }
}

pub(super) fn poster_info(
    st: &AppState,
    kind: PosterKind,
    url: String,
    imdb_id: String,
) -> PosterInfo {
    let raw = poster_identity(&url, &imdb_id);
    let identity = if raw.is_empty() {
        raw
    } else {
        resolve_poster(&st.posters.alias, raw)
    };
    let image = if identity.is_empty() {
        None
    } else {
        st.posters.cache.peek(&identity).cloned()
    };
    PosterInfo {
        kind,
        url,
        imdb_id,
        identity,
        image,
    }
}

/// Shows covers, and the posters on a show's page and an info page, at the size chosen in
/// Settings (`config.large_covers`), when it is not the size shown. The posters in memory were
/// decoded at the other size, so they are let go, and asked for again as the view and the pages,
/// laid out anew, show them.
pub(super) fn use_cover_size(ui: &MainWindow, st: &mut AppState) {
    let metrics = ui.global::<ShelfMetrics>();
    if metrics.get_large() != st.config.large_covers {
        metrics.set_large(st.config.large_covers);
    }
    let size = poster_pixels(ui);
    if size == st.posters.size {
        return;
    }
    st.posters.size = size;
    if let Some(posters) = &st.posters.service {
        posters.forget_queued();
    }
    st.posters.cache = PosterLru::new(POSTER_MEMORY);
    refresh(ui, st);
}

/// A cover's size in physical pixels: posters are decoded at the size they are drawn.
pub(super) fn poster_pixels(ui: &MainWindow) -> (u32, u32) {
    let metrics = ui.global::<ShelfMetrics>();
    let scale = ui.window().scale_factor();
    let pixels = |logical: f32| ((logical * scale).round() as u32).max(1);
    (
        pixels(metrics.get_cover_width()),
        pixels(metrics.get_cover_height()),
    )
}

/// Asks the poster workers for a poster, a movie's or a show's (`kind`); they skip one already
/// being fetched, or that failed a moment ago.
fn request_poster(ui: &MainWindow, st: &AppState, kind: PosterKind, url: &str, imdb_id: &str) {
    let Some(posters) = &st.posters.service else {
        return;
    };
    // A URL found this session spares a second OMDb lookup.
    let url = if url.trim().is_empty() {
        st.posters
            .alias
            .get(&poster_identity("", imdb_id))
            .cloned()
            .unwrap_or_default()
    } else {
        url.to_string()
    };
    let (width, height) = poster_pixels(ui);
    posters.request(PosterRequest {
        kind,
        url,
        imdb_id: imdb_id.to_string(),
        width,
        height,
    });
}

/// Asks for a poster that is not in memory yet.
pub(super) fn want_poster(ui: &MainWindow, st: &AppState, info: &PosterInfo) {
    if info.image.is_none() && !info.identity.is_empty() {
        request_poster(ui, st, info.kind, &info.url, &info.imdb_id);
    }
}

/// Lays the shelf view's covers out in lines for the shelf list. Posters already in memory are
/// shown at once; the layout gets a new build number, so every cover on screen reports itself
/// again (see `cover_shown`).
pub(super) fn layout_shelf_lines(st: &mut AppState) {
    st.shelf.build = st.shelf.build.wrapping_add(1);
    let alias = &st.posters.alias;
    let cache = &st.posters.cache;
    let layout = layout_shelf(
        &st.shelf.view,
        st.shelf.columns,
        st.shelf.folded.for_scope(&st.browse.displayed.1),
        st.shelf.headings,
        st.shelf.build,
        |identity| resolve_poster(alias, identity),
        |identity| cache.peek(identity).cloned(),
    );
    st.shelf.lines.set_vec(layout.lines);
    st.shelf.line_covers = layout.line_covers;
    st.shelf.slots = layout.slots;
    st.shelf.by_poster = layout.by_poster;
}

pub(super) fn clear_shelf(st: &mut AppState) {
    st.shelf.view = ShelfView::default();
    st.shelf.lines.set_vec(Vec::new());
    st.shelf.line_covers.clear();
    st.shelf.slots.clear();
    st.shelf.by_poster.clear();
}

/// Puts a poster on one cover, or takes it off (`None`); nothing happens when the cover already
/// shows that.
fn set_cover_poster(shelf: &ShelfState, slot: &CoverSlot, poster: Option<&Image>) {
    let Some(model) = shelf.line_covers.get(slot.line) else {
        return;
    };
    let Some(mut cover) = model.row_data(slot.position) else {
        return;
    };
    match poster {
        Some(image) => {
            if cover.has_poster && cover.poster == *image {
                return;
            }
            cover.poster = image.clone();
            cover.has_poster = true;
        }
        None => {
            if !cover.has_poster {
                return;
            }
            cover.poster = Image::default();
            cover.has_poster = false;
        }
    }
    model.set_row_data(slot.position, cover);
}

/// Shows a poster that is now in memory, or (`None`) takes one that left memory off the covers.
/// The info page and the series panel keep a poster they show; it is one image each.
fn show_poster(ui: &MainWindow, st: &AppState, identity: &str, image: Option<&Image>) {
    if let Some(keys) = st.shelf.by_poster.get(identity) {
        for key in keys {
            if let Some(slot) = st.shelf.slots.get(key) {
                set_cover_poster(&st.shelf, slot, image);
            }
        }
    }
    let Some(image) = image else { return };
    let details_page = ui.global::<DetailsData>();
    let mut details = details_page.get_state();
    if details.visible && st.details.poster == identity && details.poster != *image {
        details.poster = image.clone();
        details.has_poster = true;
        details_page.set_state(details);
    }
    let series = ui.global::<SeriesData>();
    let mut panel = series.get_state();
    if panel.visible && st.series.poster == identity && panel.poster != *image {
        panel.poster = image.clone();
        panel.has_poster = true;
        series.set_state(panel);
    }
}

/// A cover came into view: show its poster from memory, or ask the workers for it.
fn cover_shown(ui: &MainWindow, st: &mut AppState, key: &str, build: i32) {
    if build != st.shelf.build {
        return;
    }
    let Some(slot) = st.shelf.slots.get(key) else {
        return;
    };
    if slot.identity.is_empty() {
        return;
    }
    let identity = slot.identity.clone();
    if let Some(image) = st.posters.cache.get(&identity).cloned() {
        // In memory, and now the most recently used. Covers laid out before it arrived get it.
        if let Some(slot) = st.shelf.slots.get(key) {
            set_cover_poster(&st.shelf, slot, Some(&image));
        }
        return;
    }
    let (kind, url, imdb_id) = (
        slot.poster_kind,
        slot.poster_url.clone(),
        slot.poster_imdb_id.clone(),
    );
    request_poster(ui, st, kind, &url, &imdb_id);
}

/// Copies a decoded poster into the form Slint draws. Called on the poster worker's own thread.
pub(super) fn screen_pixels(poster: image::RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(poster.as_raw(), poster.width(), poster.height())
}

/// Applies a poster outcome after the UI thread has checked its library, keys and size.
pub(super) fn handle_poster_outcome(
    ui: &MainWindow,
    outcome: PosterOutcome<SharedPixelBuffer<Rgba8Pixel>>,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    match outcome {
        PosterOutcome::UrlFound {
            imdb_id,
            previous,
            url,
        } => {
            poster_url_found(ui, &mut st, &imdb_id, &previous, url);
        }
        PosterOutcome::Ready {
            identity,
            url,
            pixels,
        } => poster_ready(ui, &mut st, identity, url, pixels),
        // The covers keep their placeholder; the workers do not try again for a while.
        PosterOutcome::Unavailable => {}
    }
}

/// A service supplied a usable poster URL for an IMDb ID: covers that asked by ID go by the URL from now on,
/// and the catalog keeps it, so the next session needs no lookup.
fn poster_url_found(
    ui: &MainWindow,
    st: &mut AppState,
    imdb_id: &str,
    previous: &str,
    url: String,
) {
    let asked_as = poster_identity("", imdb_id);
    let alias = st
        .posters
        .alias
        .get(&asked_as)
        .map(String::as_str)
        .unwrap_or("");
    let update_alias = alias.is_empty() || alias == previous || alias == url.as_str();
    let replace_alias = update_alias && alias == previous;
    if update_alias {
        st.posters.alias.insert(asked_as.clone(), url.clone());
        if let Some(keys) = st.shelf.by_poster.remove(&asked_as) {
            for key in &keys {
                if let Some(slot) = st.shelf.slots.get_mut(key) {
                    slot.identity = url.clone();
                    slot.poster_url = url.clone();
                }
            }
            st.shelf
                .by_poster
                .entry(url.clone())
                .or_default()
                .extend(keys);
        }
        if st.details.poster == asked_as {
            st.details.poster = url.clone();
        }
        if st.series.poster == asked_as {
            st.series.poster = url.clone();
        }
    }
    let changed = st
        .catalog
        .apply_poster_url(imdb_id, previous, &url, replace_alias);
    if changed.keys.is_empty() {
        return;
    }
    if !previous.is_empty() {
        refresh(ui, st);
    }
    if st.catalog_folder.is_some() {
        st.posters.urls_unsaved.keys.extend(changed.keys);
        st.posters
            .urls_unsaved
            .old_posters
            .extend(changed.old_posters);
        if !st.posters.save_timer.running() {
            let weak = ui.as_weak();
            st.posters.save_timer.start(
                slint::TimerMode::SingleShot,
                POSTER_SAVE_DELAY,
                move || {
                    if let Some(ui) = weak.upgrade() {
                        save_poster_urls(&ui, &mut app().borrow_mut());
                    }
                },
            );
        }
    }
}

/// Queues a catalog save for poster URLs added to the open catalog (nothing if they were added
/// to a catalog that is no longer open).
pub(super) fn save_poster_urls(ui: &MainWindow, st: &mut AppState) {
    let mut pending = std::mem::take(&mut st.posters.urls_unsaved);
    if !pending.keys.is_empty() {
        save_record_edits(ui, st, &mut pending, false);
    }
}

/// A decoded poster arrived: keep it in memory (under its URL) and show it wherever it is wanted.
fn poster_ready(
    ui: &MainWindow,
    st: &mut AppState,
    identity: String,
    url: String,
    pixels: SharedPixelBuffer<Rgba8Pixel>,
) {
    // A window can also change display scale while a decode is in progress.
    if (pixels.width(), pixels.height()) != poster_pixels(ui) {
        return;
    }
    let bytes = pixels.width() as usize * pixels.height() as usize * 4;
    let image = Image::from_rgba8(pixels);
    let key = if url.is_empty() {
        identity.clone()
    } else {
        url
    };
    for gone in st.posters.cache.insert(key.clone(), image.clone(), bytes) {
        show_poster(ui, st, &gone, None);
    }
    show_poster(ui, st, &key, Some(&image));
    if key != identity && st.posters.alias.get(&identity) == Some(&key) {
        show_poster(ui, st, &identity, Some(&image));
    }
}

/// After a watched toggle, updates the toggled title's cover in place: a movie's badge, or its
/// series' badge and progress.
pub(super) fn update_cover_watched(
    shelf: &mut ShelfState,
    cover_key: &str,
    watched: bool,
    progress: String,
) {
    let Some(cover) = shelf.view.cover_mut(cover_key) else {
        return;
    };
    cover.watched = watched;
    cover.progress = progress.clone();
    let label = cover_label(cover);
    let Some(slot) = shelf.slots.get(cover_key) else {
        return;
    };
    let Some(model) = shelf.line_covers.get(slot.line) else {
        return;
    };
    if let Some(mut cover) = model.row_data(slot.position) {
        cover.watched = watched;
        cover.progress = progress.into();
        cover.label = label.into();
        model.set_row_data(slot.position, cover);
    }
}

/// Points the poster lookups at the keys in the settings, and asks again for the posters the
/// old keys could not find: the covers on screen ask afresh.
pub(super) fn use_poster_keys(st: &mut AppState) {
    {
        let mut keys = st.posters.keys.lock().unwrap_or_else(|p| p.into_inner());
        keys.omdb.clone_from(&st.config.omdb_api_key);
        keys.tmdb.clone_from(&st.config.tmdb_read_access_token);
        keys.revision = keys.revision.wrapping_add(1);
    }
    if let Some(posters) = &st.posters.service {
        posters.reset_failures();
    }
    // The caller refreshes the shelves and both detail views together.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_choices_in_unmatched_do_not_hide_new_searches() {
        let mut folds = FoldedSections::default();
        folds
            .for_scope(&Scope::Unmatched)
            .insert(shelf::TV_SECTION.into());
        folds.change_query("", "Harbour");
        assert!(folds.for_scope(&Scope::Everything).is_empty());
        folds
            .for_scope(&Scope::Everything)
            .insert(shelf::MOVIES_SECTION.into());
        // Sorting, refreshing and switching to List and back reuse the query.
        folds.change_query("Harbour", "Harbour");
        assert!(
            folds
                .for_scope(&Scope::Everything)
                .contains(shelf::MOVIES_SECTION)
        );
        folds.change_query("Harbour", "Winter");
        assert!(folds.for_scope(&Scope::Everything).is_empty());
        folds.change_query("Winter", "");
        let saved = folds.for_scope(&Scope::Unmatched);
        assert!(saved.contains(shelf::TV_SECTION));
        assert!(!saved.contains(shelf::MOVIES_SECTION));
    }
}
