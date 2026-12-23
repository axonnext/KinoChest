//! The shelves laid out for the window: headings, and lines of covers.
use crate::Core::{
    models::PosterKind,
    posters::poster_identity,
    shelf::{self, Cover, ShelfView},
};
use crate::MainWindow::bindings::{ShelfCover, ShelfRow};
use crate::ViewModels::tooltips::tooltip_text;
use slint::{Image, ModelRc, VecModel};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

/// `ShelfRow::kind` values (see `covers.slint`).
const SHELF_SECTION: i32 = 0;
const SHELF_GENRE: i32 = 1;
const SHELF_COVERS: i32 = 2;

/// Where a cover sits in the shelf list, and the poster it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoverSlot {
    /// The shelf list entry (a line of covers) it is on, and its position on the line.
    pub(crate) line: usize,
    pub(crate) position: usize,
    /// The poster's identity, as the caller resolved it (see [`poster_identity`]); empty when the
    /// cover has no way to a poster.
    pub(crate) identity: String,
    /// A movie's poster or a show's.
    pub(crate) poster_kind: PosterKind,
    pub(crate) poster_url: String,
    pub(crate) poster_imdb_id: String,
}

/// The shelf view laid out for Slint: one model entry per heading or line of covers, each line
/// with a model of its own covers so that a single cover can be updated in place.
#[derive(Default)]
pub(crate) struct ShelfLayout {
    pub(crate) lines: Vec<ShelfRow>,
    /// One per entry of `lines` (empty for headings).
    pub(crate) line_covers: Vec<Rc<VecModel<ShelfCover>>>,
    /// Every cover on screen or off, by cover key (not those of a folded section).
    pub(crate) slots: HashMap<String, CoverSlot>,
    /// Cover keys by poster identity.
    pub(crate) by_poster: HashMap<String, Vec<String>>,
}

/// Keep the existing full label independent of what the user sees on hover.
pub(crate) fn cover_label(cover: &Cover) -> String {
    let mut parts = vec![cover.title.clone()];
    if !cover.caption.is_empty() {
        parts.push(cover.caption.clone());
    }
    if cover.watched {
        parts.push("Watched".to_string());
    } else if !cover.progress.is_empty() {
        parts.push(format!("{} watched", cover.progress));
    }
    if !cover.next.is_empty() {
        if cover.matched_episode {
            parts.push(format!("Match · {}", cover.next));
        } else {
            parts.push(format!("Next: {}", cover.next));
        }
    }
    if let Some(shelf::CoverTarget::Movie(key)) = shelf::cover_target(&cover.key)
        && key.contains('/')
    {
        parts.push(crate::Core::scanner::shown_key(key));
    }
    parts.join(" · ")
}

struct CoverText {
    label_year: String,
    tooltip: String,
    label: String,
}

impl CoverText {
    fn prepare(cover: &Cover) -> Self {
        Self {
            label_year: cover
                .label_year
                .map(|year| year.to_string())
                .unwrap_or_default(),
            tooltip: tooltip_text(&cover.title, cover.year, cover.title_from_file),
            label: cover_label(cover),
        }
    }

    // Only the caller touches Slint strings, images and models.
    fn render(self, cover: &Cover, build: i32, poster: Option<Image>) -> ShelfCover {
        ShelfCover {
            key: cover.key.as_str().into(),
            build,
            title: cover.title.as_str().into(),
            label_year: self.label_year.into(),
            tooltip: self.tooltip.into(),
            label: self.label.into(),
            progress: cover.progress.as_str().into(),
            next: cover.next.as_str().into(),
            matched_episode: cover.matched_episode,
            has_poster: poster.is_some(),
            poster: poster.unwrap_or_default(),
            watched: cover.watched,
            is_series: cover.is_series,
            link_label: cover.link_label.into(),
            has_link: cover.has_link,
        }
    }
}

#[cfg(test)]
pub(crate) fn shelf_cover(cover: &Cover, build: i32, poster: Option<Image>) -> ShelfCover {
    CoverText::prepare(cover).render(cover, build, poster)
}

pub(crate) fn heading(kind: i32, title: &str, count: String, expanded: bool) -> ShelfRow {
    ShelfRow {
        kind,
        title: title.into(),
        count: count.into(),
        expanded,
        covers: ModelRc::default(),
        next_lines: false,
    }
}

/// Lays the shelf view out as an outline (see [`shelf::layout_items`]) with up to `columns`
/// covers on a line and the `headings` the view takes; sections whose title is in `folded` show
/// their heading only. `resolve` maps a poster identity to the one the caller keeps posters under
/// (a URL found for an IMDb ID), and `poster_for` gives the poster already in memory for a
/// resolved identity.
pub(crate) fn layout_shelf(
    view: &ShelfView,
    columns: usize,
    folded: &HashSet<String>,
    headings: shelf::Headings,
    build: i32,
    resolve: impl Fn(String) -> String,
    mut poster_for: impl FnMut(&str) -> Option<Image>,
) -> ShelfLayout {
    enum Part<'a> {
        Heading(i32, &'a str, String, bool),
        Cover(&'a Cover, usize, CoverText, String),
    }

    // Count work by visible covers, independent of window width. A heading
    // takes one place in the stream. A cover line can straddle worker batches.
    let items = shelf::layout_items(view, columns, folded, headings);
    let parts = items.iter().flat_map(|item| {
        let count = match item {
            shelf::ShelfItem::Covers(covers) => covers.len(),
            _ => 1,
        };
        (0..count).map(move |i| (item, i))
    });
    let mut layout = ShelfLayout {
        lines: Vec::with_capacity(items.len()),
        line_covers: Vec::with_capacity(items.len()),
        ..Default::default()
    };
    let mut row = Vec::new();
    crate::Core::parallel::project(
        parts,
        64,
        |(item, i)| match item {
            shelf::ShelfItem::Section { section, expanded } => Part::Heading(
                SHELF_SECTION,
                section.title,
                section.count_label(section.cover_count()),
                *expanded,
            ),
            shelf::ShelfItem::Genre(genre) => Part::Heading(
                SHELF_GENRE,
                &genre.genre,
                genre.covers.len().to_string(),
                true,
            ),
            shelf::ShelfItem::Covers(covers) => {
                let cover = &covers[i];
                Part::Cover(
                    cover,
                    covers.len(),
                    CoverText::prepare(cover),
                    poster_identity(&cover.poster_url, &cover.poster_imdb_id),
                )
            }
        },
        |part| {
            let (cover, count, text, raw) = match part {
                Part::Heading(kind, title, label, expanded) => {
                    layout.lines.push(heading(kind, title, label, expanded));
                    layout.line_covers.push(Rc::new(VecModel::default()));
                    return;
                }
                Part::Cover(cover, count, text, raw) => (cover, count, text, raw),
            };
            let index = layout.lines.len();
            let position = row.len();
            if position == 0 {
                row.reserve_exact(count);
            }
            let identity = if raw.is_empty() { raw } else { resolve(raw) };
            let poster = if identity.is_empty() {
                None
            } else {
                layout
                    .by_poster
                    .entry(identity.clone())
                    .or_default()
                    .push(cover.key.clone());
                poster_for(&identity)
            };
            layout.slots.insert(
                cover.key.clone(),
                CoverSlot {
                    line: index,
                    position,
                    identity,
                    poster_kind: if cover.is_series {
                        PosterKind::Show
                    } else {
                        PosterKind::Movie
                    },
                    poster_url: cover.poster_url.clone(),
                    poster_imdb_id: cover.poster_imdb_id.clone(),
                },
            );
            row.push(text.render(cover, build, poster));
            if row.len() == count {
                let next_lines = row.iter().any(|cover| !cover.next.is_empty());
                let model = Rc::new(VecModel::from(std::mem::take(&mut row)));
                layout.lines.push(ShelfRow {
                    kind: SHELF_COVERS,
                    title: Default::default(),
                    count: Default::default(),
                    expanded: true,
                    covers: ModelRc::from(model.clone()),
                    next_lines,
                });
                layout.line_covers.push(model);
            }
        },
    );
    layout
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        fixtures::catalog,
        models::{AxonDirectoryCatalog, SortMode},
        parallel,
        shelf::Scope,
    };
    use slint::Model;

    #[test]
    fn shelf_layout_crosses_worker_windows_without_splitting_rows_or_reordering_posters() {
        use std::cell::Cell;

        let mut view =
            shelf::build_shelf_view(&catalog(), "", &Scope::Everything, SortMode::TitleAsc);
        let seed = view.sections[0].shelves[0].covers[0].clone();
        let count = parallel::ROW_BATCH + 13;
        view.sections[0].shelves[0].covers = (0..count)
            .map(|i| {
                let mut cover = seed.clone();
                cover.key = shelf::movie_cover_key(&format!("Été/{i}.mkv"));
                cover.title = format!("Film {i}");
                cover.poster_url.clear();
                cover.poster_imdb_id = format!("tt{:07}", i + 1);
                cover.label_year = (i % 2 == 0).then_some(1999);
                if i == parallel::ROW_BATCH - 2 {
                    cover.next = "Next title".into();
                }
                cover
            })
            .collect();
        let folded = HashSet::from([view.sections[1].title.to_owned()]);
        let caller = std::thread::current().id();
        let resolved = Cell::new(0usize);
        let mut requested = 0usize;
        let columns = 13;
        let layout = layout_shelf(
            &view,
            columns,
            &folded,
            shelf::Headings::SectionsAndGenres,
            42,
            |raw| {
                assert_eq!(std::thread::current().id(), caller);
                let n = resolved.get() + 1;
                assert_eq!(raw, format!("imdb:tt{n:07}"));
                resolved.set(n);
                "shared".to_string()
            },
            |key| {
                assert_eq!(std::thread::current().id(), caller);
                assert_eq!(key, "shared");
                requested += 1;
                assert_eq!(resolved.get(), requested);
                None
            },
        );
        assert_eq!(requested, count);
        assert_eq!(layout.lines.len(), count.div_ceil(columns) + 3);
        assert!(!layout.lines.last().unwrap().expanded);
        assert_eq!(layout.slots.len(), count);
        let order = &layout.by_poster["shared"];
        assert_eq!(order.len(), count);
        for (i, cover) in view.sections[0].shelves[0].covers.iter().enumerate() {
            let line = i / columns + 2;
            let position = i % columns;
            let slot = &layout.slots[&cover.key];
            assert_eq!((slot.line, slot.position), (line, position));
            assert_eq!(order[i], cover.key);
            let actual = layout.line_covers[line].row_data(position).unwrap();
            assert_eq!(actual.key.as_str(), cover.key);
            assert_eq!(actual.build, 42);
            assert_eq!(actual.label.as_str(), cover_label(cover));
            assert_eq!(actual.tooltip.as_str(), format!("Film {i} (1999)"));
            assert_eq!(
                actual.label_year.as_str(),
                if i % 2 == 0 { "1999" } else { "" }
            );
            assert_eq!(
                layout.lines[line].next_lines,
                line == (parallel::ROW_BATCH - 2) / columns + 2
            );
        }
    }

    #[test]
    fn the_shelf_layout_indexes_every_cover_and_its_poster() {
        let mut catalog = catalog();
        catalog
            .entries
            .get_mut("a.mkv")
            .unwrap()
            .set_poster_url("https://x/alpha.jpg".into());
        let view = shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
        let alpha = Image::from_rgba8(slint::SharedPixelBuffer::new(4, 6));
        let layout = layout_shelf(
            &view,
            1,
            &HashSet::new(),
            shelf::Headings::SectionsAndGenres,
            7,
            |identity| {
                if identity == "imdb:tt1000001" {
                    "https://x/show.jpg".to_string()
                } else {
                    identity
                }
            },
            |identity| (identity == "https://x/alpha.jpg").then(|| alpha.clone()),
        );
        // Movies › Drama: Alpha, Beta (one a line at one column); Television › Unsorted: the show.
        let shape: Vec<(i32, &str, &str)> = layout
            .lines
            .iter()
            .map(|l| (l.kind, l.title.as_str(), l.count.as_str()))
            .collect();
        assert_eq!(
            shape,
            [
                (SHELF_SECTION, "Movies", "2 movies"),
                (SHELF_GENRE, "Drama", "2"),
                (SHELF_COVERS, "", ""),
                (SHELF_COVERS, "", ""),
                (SHELF_SECTION, "Television", "1 show"),
                (SHELF_GENRE, "Unsorted", "1"),
                (SHELF_COVERS, "", ""),
            ]
        );
        assert!(layout.lines[0].expanded);
        assert_eq!(layout.line_covers.len(), layout.lines.len());
        assert_eq!(
            layout.line_covers[0].row_count(),
            0,
            "headings have no covers"
        );

        let alpha_key = shelf::movie_cover_key("a.mkv");
        let slot = &layout.slots[&alpha_key];
        assert_eq!((slot.line, slot.position), (2, 0));
        assert_eq!(slot.identity, "https://x/alpha.jpg");
        let cover = layout.line_covers[2].row_data(0).unwrap();
        assert_eq!(cover.key.as_str(), alpha_key);
        assert_eq!(cover.build, 7);
        assert_eq!(cover.tooltip.as_str(), "Alpha (1999)");
        assert_eq!(cover.label.as_str(), "Alpha · 1999 · ★ 8.5");
        assert!(
            cover.has_poster,
            "a poster already in memory is shown at once"
        );
        assert!(!layout.line_covers[3].row_data(0).unwrap().has_poster);

        // Identities are resolved: the show's IMDb ID maps to the URL found for it.
        let show_key = shelf::series_cover_key("id:tt1000001");
        assert_eq!(layout.slots[&show_key].identity, "https://x/show.jpg");
        assert_eq!(layout.by_poster["https://x/show.jpg"], [show_key]);
        assert_eq!(
            layout.by_poster["imdb:tt0000001"],
            [shelf::movie_cover_key("b.mkv")]
        );

        // A folded section keeps its heading, and its covers leave the index.
        let folded: HashSet<String> = [shelf::MOVIES_SECTION.to_string()].into();
        let short = layout_shelf(
            &view,
            1,
            &folded,
            shelf::Headings::SectionsAndGenres,
            8,
            |i| i,
            |_| None,
        );
        assert_eq!(short.lines.len(), 4);
        assert_eq!(short.lines[0].kind, SHELF_SECTION);
        assert!(!short.lines[0].expanded);
        assert!(!short.slots.contains_key(&alpha_key));
    }

    #[test]
    fn cover_labels_distinguish_watched_movies_and_completed_shows_from_partial_progress() {
        let mut catalog = catalog();
        let labels = |catalog: &AxonDirectoryCatalog| {
            let view = shelf::build_shelf_view(catalog, "", &Scope::Everything, SortMode::TitleAsc);
            view.sections
                .iter()
                .flat_map(|section| &section.shelves)
                .flat_map(|shelf| &shelf.covers)
                .map(|cover| shelf_cover(cover, 1, None).label.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&catalog),
            [
                "Alpha · 1999 · ★ 8.5",
                "Beta · 2001 · ★ 7.0 · Watched",
                "Show · 2019 - Present · 2 ep",
            ]
        );
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_watched(true);
        assert_eq!(
            labels(&catalog)[2],
            "Show · 2019 - Present · 2 ep · 1/2 watched"
        );
        catalog
            .entries
            .get_mut("s1e2.mkv")
            .unwrap()
            .set_watched(true);
        assert_eq!(
            labels(&catalog)[2],
            "Show · 2019 - Present · 2 ep · Watched"
        );
        catalog.entries.get_mut("b.mkv").unwrap().set_watched(false);
        assert_eq!(labels(&catalog)[1], "Beta · 2001 · ★ 7.0");
    }

    #[test]
    fn a_series_tooltip_omits_progress() {
        let mut catalog = catalog();
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_watched(true);
        let view = shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
        let show = &view.sections[1].shelves[0].covers[0];
        assert_eq!(show.progress, "1/2");
        assert_eq!(shelf_cover(show, 1, None).tooltip.as_str(), "Show (2019)");
        assert_eq!(
            cover_label(show),
            "Show · 2019 - Present · 2 ep · 1/2 watched"
        );
    }
}
