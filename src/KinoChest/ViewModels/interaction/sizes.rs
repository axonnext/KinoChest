//! The size chosen in Settings, on the shelves and in the list, and which titles have a tooltip.
use super::*;
use crate::{
    Core::{
        fixtures::{episode, movie},
        models::AxonCatalogRecord,
    },
    MainWindow::bindings::CoversData,
    ViewModels::{app, refresh, register, session::Session},
};
use slint::{LogicalPosition, platform::WindowEvent};

const LONG_MOVIE: &str = "The Long Night of the Lighthouse Keeper on Signal Ridge and His Ferry";
const LONG_SHOW: &str =
    "The Extraordinary Voyages of Captain Harbour and the Crew of the North Shore";
const LONG_EPISODE: &str =
    "The One in Which the Whole Crew Misses the Last Ferry Home Before a Storm";

/// The library open in a window of the usual size: short titles, and a long one of each kind.
fn session(name: &str) -> Session {
    let session = Session::start(name);
    let ui = &session.ui;
    paging::register(ui);
    register(ui);
    {
        let rc = app();
        let mut st = rc.borrow_mut();
        let entries = &mut st.catalog.entries;
        for n in 10..40 {
            let film = movie(&format!("Film {n}"), "1979", "8.5", false);
            entries.insert(format!("Film {n}.mkv"), film);
        }
        entries.insert(
            "Lighthouse.mkv".into(),
            movie(LONG_MOVIE, "1999", "7.1", false),
        );
        for (id, number) in [("tt1000001", 1), ("tt1000001", 2), ("tt1000002", 1)] {
            let mut row = episode(id, "2019", 1, number);
            if let AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                ..
            } = &mut row
            {
                if id == "tt1000002" {
                    *show_name = LONG_SHOW.into();
                } else if number == 2 {
                    *episode_name = LONG_EPISODE.into();
                }
            }
            entries.insert(format!("{id}/S01E0{number}.mkv"), row);
        }
        ui.global::<LibraryData>().set_opened(true);
        refresh(ui, &mut st);
    }
    session.show(1080, 550);
    session
}

/// What a click or a new view asks for is laid out on the next turns of the window.
fn settle(session: &Session) {
    for _ in 0..3 {
        session.draw();
    }
}

fn middle(place: LogicalRect) -> (f32, f32) {
    let (origin, size) = (place.origin, place.size);
    (origin.x + size.width / 2., origin.y + size.height / 2.)
}

fn press(session: &Session, label: &str) {
    let (x, y) = middle(place_of(&session.ui, label));
    session.click(x, y);
    settle(session);
}

/// All under Movies (5) or Television (6), or Missing Ratings (9), with what a search leaves of it.
fn open(session: &Session, tab: i32, search: &str) {
    let browse = session.ui.global::<BrowseData>();
    browse.set_tab(tab);
    browse.set_query(search.into());
    browse.invoke_updated();
    settle(session);
}

/// Settings, View, the size and Save, as the mouse does it.
fn choose(session: &Session, size: &str) {
    let settings = session.ui.global::<SettingsData>();
    settings.invoke_open();
    session.draw();
    for label in ["View", size, "Save"] {
        press(session, label);
    }
    assert!(!settings.get_shown());
}

#[test]
fn large_covers_fill_the_shelves_until_normal_is_chosen_again() {
    let session = session("cover-size");
    let ui = &session.ui;
    open(&session, 5, "");
    // How wide a cover is drawn, and how many stand on a full line.
    let shelves = || {
        let lines = ui.global::<CoversData>().get_lines();
        let full = lines.iter().map(|line| line.covers.row_count()).max();
        assert_eq!(full, Some(ui.get_shelf_columns() as usize));
        let first = lines.iter().find_map(|line| line.covers.row_data(0));
        (place_of(ui, &first.unwrap().label).size.width, full)
    };
    let normal = shelves();
    assert_eq!(normal.0, 80.);
    choose(&session, "Large");
    let large = shelves();
    assert_eq!(large.0, 120.);
    assert!(large.1 < normal.1, "{large:?} after {normal:?}");
    assert!(app().borrow().config.large_covers);
    choose(&session, "Normal");
    assert_eq!(shelves(), normal);
}

#[test]
fn large_rows_are_half_as_big_again_and_only_they_wrap_a_long_title() {
    let session = session("row-size");
    let ui = &session.ui;
    press(&session, "List");
    // The first row with a short title and the one with a long title: the size of a button, and
    // where the row has its middle.
    let rows = |tab, button, short: &str, long: &str| {
        [short, long].map(|title| {
            open(&session, tab, title);
            let place = place_of(ui, button);
            (place.size, middle(place).1)
        })
    };
    let list = || {
        [
            rows(5, "Info", "Film 10", LONG_MOVIE),
            rows(6, "Series Info", "Show", LONG_SHOW),
        ]
    };
    let normal = list();
    choose(&session, "Large");
    let large = list();
    for (normal, large) in normal.iter().zip(&large) {
        let bigger = large[0].0.width / normal[0].0.width;
        assert!((bigger - 1.5).abs() < 0.05, "{large:?} after {normal:?}");
        assert!(large[0].0.height > 1.4 * normal[0].0.height, "{large:?}");
        // A long title stays on its line in Normal. In Large it continues below, and the
        // buttons keep their size in the middle of a higher row.
        assert_eq!(normal[0], normal[1]);
        assert_eq!(large[0].0, large[1].0);
        assert!(large[1].1 > large[0].1 + 10., "{large:?}");
    }
    // They are still buttons.
    open(&session, 5, LONG_MOVIE);
    press(&session, "Info");
    let details = ui.global::<DetailsData>().get_state();
    assert!(details.visible);
    assert_eq!(details.record_key.as_str(), "Lighthouse.mkv");
    ui.global::<DetailsData>().set_state(Default::default());

    choose(&session, "Normal");
    assert_eq!(list(), normal);
}

#[test]
fn the_size_leaves_the_episodes_on_a_shows_page_alone() {
    let session = session("season-size");
    let ui = &session.ui;
    press(&session, "List");
    let page = || {
        open(&session, 6, "Show");
        press(&session, "Episodes");
        let label = format!("Technical details for {LONG_EPISODE} · S01E02");
        let row = place_of(ui, &label);
        ui.global::<SeriesData>().set_state(Default::default());
        settle(&session);
        row
    };
    let normal = page();
    choose(&session, "Large");
    assert_eq!(page(), normal);
}

#[test]
fn movies_and_shows_have_a_tooltip_and_episodes_have_none() {
    let session = session("tooltips");
    let ui = &session.ui;
    // How many tooltips are shown once the mouse has rested on the control with this label.
    let over = |label: &str| {
        let (x, y) = middle(place_of(ui, label));
        let position = LogicalPosition::new(x, y);
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        session.draw();
        std::thread::sleep(std::time::Duration::from_millis(700));
        settle(&session);
        WindowInner::from_pub(ui.window()).active_popups().len()
    };
    press(&session, "List");
    open(&session, 5, "Film 10");
    assert_eq!(over("Film 10 (1979)"), 1);
    assert_eq!(over("Play"), 1);
    open(&session, 6, "Show");
    assert_eq!(over("Show (2019)"), 1);
    // In Missing Ratings, the only list of single episodes.
    open(&session, 9, "");
    for label in [LONG_EPISODE, "Play"] {
        assert_eq!(over(label), 0, "{label} in the list");
    }
    // On the show's page.
    open(&session, 6, "Show");
    press(&session, "Episodes");
    for label in [LONG_EPISODE, "Unwatched", "Play", "Episode Info"] {
        assert_eq!(over(label), 0, "{label} on the page");
    }
    ui.global::<SeriesData>().set_state(Default::default());
    // On an episode's own page, and on a movie's.
    let page = DetailsState {
        visible: true,
        has_poster: true,
        headline: "North Shore".into(),
        genre: "Drama".into(),
        ..Default::default()
    };
    let episode = DetailsState {
        is_episode: true,
        show_line: "Show (S01E01, 2019)".into(),
        ..page.clone()
    };
    let film = DetailsState {
        tooltip: "North Shore (2019)".into(),
        ..page
    };
    let details = ui.global::<DetailsData>();
    let labels = ["North Shore", "Genre: Drama", "Play in Default Player"];
    details.set_state(film);
    settle(&session);
    for label in labels {
        assert_eq!(over(label), 1, "{label} of a movie");
    }
    details.set_state(episode);
    settle(&session);
    for label in labels.into_iter().chain(["Show (S01E01, 2019)"]) {
        assert_eq!(over(label), 0, "{label} of an episode");
    }
}
