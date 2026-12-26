//! Exercise the real Slint bindings with clicks, keys and the wheel, without a display server.
use super::{
    BrowseData, CatalogMenus, CatalogRow, DetailsData, DetailsState, GenreEntry, ItemActions,
    LibraryData, MainWindow, RematchCandidateItem, RematchData, ReviewData, SeriesData,
    SeriesPanelState, SettingsData, SidebarLibraryItem, StatisticsData, TechnicalInfo,
    TechnicalRow,
    browse::{
        SEARCH_DEBOUNCE, apply_view_filters, consume_pending_search, invalidate_catalog_menus,
        sync_genre_selection, view_scope,
    },
    library::switch_library_search,
    paging,
    selection::SelectedVideo,
    series::{rebind_episode_rows, refresh_episode_rows},
    set_status,
};
use crate::Core::{
    merge,
    models::{self, AxonDirectoryCatalog},
    omdb::{self, FileFacts},
    parser,
    shelf::{self, Scope},
};
use crate::MainWindow::offscreen::{offscreen_window, offscreen_window_with_clipboard};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, LogicalRect, WindowInner,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, path::Path, rc::Rc};

mod info_focus;
mod keyboard;
mod sizes;

/// Where the window shows the control that a screen reader calls `label`. A button is as wide as
/// its text, so the place of its neighbours depends on the font of the computer.
fn place_of(ui: &MainWindow, label: &str) -> LogicalRect {
    fn find(item: ItemRc, label: &str) -> Option<ItemRc> {
        let name = item.accessible_string_property(AccessibleStringProperty::Label);
        if name.is_some_and(|name| name == label) {
            return Some(item);
        }
        std::iter::successors(item.first_child(), ItemRc::next_sibling)
            .find_map(|child| find(child, label))
    }
    let window = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let item = find(window, label).unwrap_or_else(|| panic!("nothing is called {label}"));
    let mut place = item.geometry();
    place.origin = item.map_to_window(place.origin);
    place
}

#[test]
fn changing_or_closing_a_library_clears_only_copy_specific_searches() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let first = Some(Path::new("Videos"));
    let other = Some(Path::new("Archive"));
    let browse = ui.global::<BrowseData>();
    for query in [
        r#""D:\Videos\HD\Finale.mkv""#,
        r"HD\Finale.mkv",
        "HD/Finale.mkv",
        r"\\server\Shows\Pilot.mp4",
    ] {
        browse.set_query(query.into());
        switch_library_search(&ui, None, first);
        assert_eq!(browse.get_query(), query);
        switch_library_search(&ui, first, first);
        assert_eq!(browse.get_query(), query);
        switch_library_search(&ui, first, other);
        assert!(browse.get_query().is_empty(), "{query}");
        browse.set_query(query.into());
        switch_library_search(&ui, other, None);
        assert!(browse.get_query().is_empty(), "{query}");
    }
    for query in [
        "Signal Ridge",
        "North Shore",
        "Face/Off",
        "24",
        "Finale.mkv",
        r#""Show.S02E05.mkv""#,
    ] {
        browse.set_query(query.into());
        switch_library_search(&ui, first, other);
        assert_eq!(browse.get_query(), query);
    }
}

#[test]
fn a_background_rebuild_consumes_pending_typing_without_reentering_filters() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let timer = slint::Timer::default();
    let browse = ui.global::<BrowseData>();
    browse.on_updated(|| panic!("re-entered the catalogue callback"));
    browse.set_query("North Shore".into());
    timer.start(slint::TimerMode::SingleShot, SEARCH_DEBOUNCE, || {
        panic!("duplicate search")
    });
    assert!(timer.running());
    consume_pending_search(&ui, &timer);
    assert!(!timer.running());
    let mut shown = (SharedString::default(), Scope::Nothing);
    apply_view_filters(&ui, &mut shown, 10);
    assert_eq!(shown.0.as_str(), "North Shore");
    assert_eq!(shown.1, Scope::Everything);
    consume_pending_search(&ui, &timer);
    assert!(!timer.running());
}

#[test]
fn pending_search_edits_leave_actions_on_the_displayed_result() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let mut shown = (SharedString::default(), Scope::Nothing);
    let browse = ui.global::<BrowseData>();
    browse.set_tab(7);
    browse.set_query("North Shore".into());
    apply_view_filters(&ui, &mut shown, 100);
    browse.set_query("The Ferry".into());
    assert_eq!(shown.0.as_str(), "North Shore");
    assert_eq!(shown.1, Scope::Everything);
    apply_view_filters(&ui, &mut shown, 101);
    assert_eq!(shown.0.as_str(), "The Ferry");
    browse.set_query("".into());
    assert_eq!(shown.1, Scope::Everything);
    apply_view_filters(&ui, &mut shown, 102);
    assert_eq!(shown.1, Scope::ContinueWatching);
    assert!(shown.0.is_empty());
}

#[test]
fn rebuilding_the_same_search_invalidates_its_menu_without_touching_normal_browse() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let mut shown = (SharedString::default(), Scope::Nothing);
    let revision = || ui.global::<CatalogMenus>().get_search_revision();
    let initial = revision();
    let browse = ui.global::<BrowseData>();
    browse.set_tab(6);
    apply_view_filters(&ui, &mut shown, 100);
    assert_eq!(revision(), initial);
    browse.set_query("North".into());
    apply_view_filters(&ui, &mut shown, 101);
    let opened = revision();
    assert_ne!(opened, initial);
    // The same query can now identify a different file in the same show.
    apply_view_filters(&ui, &mut shown, 102);
    let rescanned = revision();
    assert_ne!(rescanned, opened);
    browse.set_query("".into());
    apply_view_filters(&ui, &mut shown, 103);
    let cleared = revision();
    assert_ne!(cleared, rescanned);
    apply_view_filters(&ui, &mut shown, 104);
    assert_eq!(revision(), cleared);
    // The same series key has different actions in Continue Watching.
    browse.set_tab(7);
    apply_view_filters(&ui, &mut shown, 105);
    let continuing = revision();
    assert_ne!(continuing, cleared);
    browse.set_tab(6);
    apply_view_filters(&ui, &mut shown, 106);
    assert_ne!(revision(), continuing);
}

#[test]
fn catalog_menu_revision_covers_browse_and_seasons_independently_of_search() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let menus = ui.global::<CatalogMenus>();
    let mut shown = (SharedString::default(), Scope::Nothing);
    let browse_page = ui.global::<BrowseData>();
    browse_page.set_tab(6);
    apply_view_filters(&ui, &mut shown, 100);
    let initial = menus.get_catalog_revision();
    let browse = menus.get_search_revision();
    // A replacement at the same path has no new row key or search.
    invalidate_catalog_menus(&ui);
    let replaced = menus.get_catalog_revision();
    assert_ne!(replaced, initial);
    assert_eq!(menus.get_search_revision(), browse);

    // Updating the search behind a season leaves its episode menus alone.
    browse_page.set_query("North".into());
    apply_view_filters(&ui, &mut shown, 101);
    assert_ne!(menus.get_search_revision(), browse);
    assert_eq!(menus.get_catalog_revision(), replaced);
    invalidate_catalog_menus(&ui);
    assert_ne!(menus.get_catalog_revision(), replaced);
}

#[test]
fn recently_added_sidebar_switches_media_genres_and_browse_groups() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let entries = |genre: &str, count| {
        ModelRc::new(VecModel::from(vec![GenreEntry {
            genre: genre.into(),
            count,
        }]))
    };
    ui.global::<LibraryData>().set_opened(true);
    let browse = ui.global::<BrowseData>();
    browse.set_total(12);
    browse.set_recent_movie_count(3);
    browse.set_recent_tv_count(2);
    browse.set_recent_movie_genres(entries("Drama", 3));
    browse.set_recent_tv_genres(entries("Comedy", 2));
    browse.set_watched_movie_count(1);
    browse.set_watched_movie_genres(entries("Action", 1));
    browse.set_unwatched_tv_count(2);
    browse.set_unwatched_tv_genres(entries("Crime", 2));
    browse.set_movie_count(5);
    browse.set_series_count(2);
    let weak = ui.as_weak();
    browse.on_updated(move || {
        let ui = weak.upgrade().unwrap();
        ui.global::<BrowseData>()
            .set_title(view_scope(&ui, 1_800_000_000).1.title().into());
    });
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(1152, 768));
    let draw = || {
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![slint::Rgb8Pixel::default(); 1152 * 768];
                renderer.render(&mut pixels, 1152);
            });
        }
    };
    // Click the rendered Browse items, including the children which move
    // when a sibling opens. Do not set the selection from Rust.
    let click = |row: usize| {
        draw();
        let position = slint::LogicalPosition::new(79., (88 + row * 30) as f32);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    let check = |expected: &str| assert_eq!(browse.get_title().as_str(), expected);
    click(5);
    assert_eq!(browse.get_group(), 3);
    assert_eq!(browse.get_tab(), 0);
    click(6);
    assert_eq!(browse.get_recent_section(), 1);
    click(7);
    check("Recently Added › Movies › All");
    click(8);
    check("Recently Added › Movies › Drama");
    click(9);
    assert_eq!(browse.get_recent_section(), 2);
    check("");
    click(8);
    check("Recently Added › Television › All");
    click(9);
    check("Recently Added › Television › Comedy");
    browse.set_query("Alpha".into());
    ui.invoke_apply_filters();
    check("Search results");
    browse.set_query("".into());
    ui.invoke_apply_filters();
    check("Recently Added › Television › Comedy");
    click(7);
    check("");
    assert_eq!(browse.get_recent_section(), 0);
    // Enter does what a click on the entry does.
    for section in [2, 0] {
        let text = Key::Return;
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        assert_eq!(browse.get_recent_section(), section);
    }
    click(7);
    assert_eq!(browse.get_recent_section(), 2);
    click(8);
    check("Recently Added › Television › All");
    click(3);
    assert_eq!(browse.get_group(), 2);
    check("");
    click(4);
    click(6);
    check("Watched › Movies › Action");
    click(2);
    click(4);
    click(6);
    check("Unwatched › Television › Crime");
    click(2);
    check("");
    click(5);
    assert_eq!(browse.get_recent_section(), 2);
    click(8);
    check("Recently Added › Television › All");
    click(0);
    assert_eq!(browse.get_group(), 0);
    assert!(browse.get_movies_open());
    check("");
    click(1);
    check("Movies › All");
    click(6);
    assert!(!browse.get_movies_open());
    assert_eq!(browse.get_group(), 3);
    check("");
    click(8);
    check("Recently Added › Television › All");
    click(5);
    check("");
    assert_eq!(browse.get_group(), 0);
    ui.hide().unwrap();
}

#[test]
fn recently_added_compact_sidebar_reveals_the_choices_after_each_click() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let libraries: Vec<_> = (1..=9)
        .map(|i| SidebarLibraryItem {
            name: format!("Library {i}").into(),
            path: format!("Library {i}").into(),
            is_active: i == 1,
        })
        .collect();
    let library = ui.global::<LibraryData>();
    library.set_libraries(ModelRc::new(VecModel::from(libraries)));
    library.set_opened(true);
    let browse = ui.global::<BrowseData>();
    browse.set_total(42);
    browse.set_recent_movie_count(3);
    browse.set_recent_tv_count(2);
    browse.set_recent_tv_genres(ModelRc::new(VecModel::from(vec![GenreEntry {
        genre: "Comedy".into(),
        count: 2,
    }])));
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(900, 540));
    let mut pixels = vec![slint::Rgb8Pixel::default(); 900 * 540];
    let mut click = |y| {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 900);
            });
        }
        let position = slint::LogicalPosition::new(70., y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    // Only six rows fit. The same click selects three distinct rows as
    // the newly opened choices move into view, without any wheel input.
    click(231.);
    assert_eq!(browse.get_group(), 3);
    click(231.);
    assert_eq!(browse.get_recent_section(), 2);
    click(231.);
    assert_eq!(browse.get_tab(), 2);
    assert_eq!(browse.get_genre().as_str(), "Comedy");
    click(141.);
    assert_eq!(browse.get_recent_section(), 1);
    click(171.);
    assert_eq!(browse.get_tab(), 5);
    ui.hide().unwrap();
}

#[test]
fn clearing_a_focused_search_restores_the_genre_before_the_next_click() {
    check_mouse_clear(true);
}

#[test]
fn clearing_search_after_a_browse_click_does_not_require_refocusing_the_box() {
    check_mouse_clear(false);
}

fn check_mouse_clear(focused: bool) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let now = 1_800_000_000;
    let shown = Rc::new(RefCell::new((SharedString::default(), Scope::Nothing)));
    let output = shown.clone();
    let weak = ui.as_weak();
    let browse = ui.global::<BrowseData>();
    browse.on_updated(move || {
        let ui = weak.upgrade().unwrap();
        let mut displayed = output.borrow_mut();
        apply_view_filters(&ui, &mut displayed, now);
        let browse_page = ui.global::<BrowseData>();
        browse_page.set_title(displayed.1.title().into());
        browse_page.set_searching(displayed.1 == Scope::Everything);
    });
    // A normal edit can wait. Clearing must update the displayed action
    // target synchronously, without waiting for the typing timer to fire.
    browse.on_search_edited(|| {});
    ui.global::<LibraryData>().set_opened(true);
    browse.set_movie_count(2);
    browse.set_series_count(1);
    browse.set_total(4);
    if focused {
        browse.set_group(3);
        browse.set_recent_section(2);
        browse.set_recent_tv_count(1);
        browse.set_recent_tv_genres(ModelRc::new(VecModel::from(vec![GenreEntry {
            genre: "Drama".into(),
            count: 1,
        }])));
        browse.set_tab(2);
        browse.set_filter(3);
        browse.set_genre("Drama".into());
    } else {
        browse.set_tab(7);
    }
    let original = view_scope(&ui, now);
    ui.show().unwrap();
    let menus = ui.global::<CatalogMenus>();
    for (width, height) in [(1152, 768), (900, 540), (900, 470)] {
        window.set_size(slint::PhysicalSize::new(width, height));
        let click = |x, y| {
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|renderer| {
                    let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
                    renderer.render(&mut pixels, width as usize);
                });
            }
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            ui.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            ui.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        browse.set_movies_open(false);
        click(306., 75.);
        browse.set_query("North Shore".into());
        ui.invoke_apply_filters();
        if !focused {
            // Opening Movies moves focus to Browse but leaves the
            // standalone Continue Watching destination and query intact.
            click(78., if height == 540 { 81. } else { 88. });
            assert!(browse.get_movies_open());
        }
        assert!(browse.get_searching());
        let revision = menus.get_search_revision();
        // Both clear controls use the same mouse position at the right
        // edge of Search in the rendered toolbar, just before Shelf.
        click(place_of(&ui, "Shelf").min_x() - 28., 76.);
        assert!(
            browse.get_query().is_empty(),
            "width {width}, focused {focused}"
        );
        assert!(!browse.get_searching(), "width {width}, focused {focused}");
        assert_eq!(*shown.borrow(), original);
        assert_ne!(menus.get_search_revision(), revision);
        // Clicking Clear leaves the box ready for the next title.
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "H".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "H".into() });
        assert_eq!(browse.get_query().as_str(), "H");
        assert_eq!(*shown.borrow(), original);
    }
    ui.hide().unwrap();
}

#[test]
fn browse_navigation_ends_search_only_when_a_destination_is_chosen() {
    check_search_navigation(false);
}

#[test]
fn clearing_search_reopens_the_selected_browse_branch() {
    check_search_navigation(true);
}

fn check_search_navigation(restore: bool) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let list = || {
        ModelRc::new(VecModel::from(vec![GenreEntry {
            genre: "Drama".into(),
            count: 2,
        }]))
    };
    let library = ui.global::<LibraryData>();
    library.set_opened(true);
    let browse = ui.global::<BrowseData>();
    browse.set_total(12);
    browse.set_recent_movie_count(2);
    browse.set_recent_tv_count(2);
    browse.set_recent_movie_genres(list());
    browse.set_recent_tv_genres(list());
    browse.set_movie_count(5);
    browse.set_series_count(3);
    browse.set_movie_genres(list());
    let weak = ui.as_weak();
    browse.on_updated(move || {
        let ui = weak.upgrade().unwrap();
        let (_, scope) = view_scope(&ui, 1_800_000_000);
        let browse_page = ui.global::<BrowseData>();
        browse_page.set_searching(scope == Scope::Everything);
        browse_page.set_title(scope.title().into());
    });
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(1152, 768));
    let mut pixels = vec![slint::Rgb8Pixel::default(); 1152 * 768];
    let mut click_at = |x, y| {
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 1152);
            });
        }
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    let mut click = |row: usize| click_at(79., (88 + row * 30) as f32);
    let search = || {
        let browse_data = ui.global::<BrowseData>();
        browse_data.set_query("North".into());
        ui.invoke_apply_filters();
        assert!(browse_data.get_searching());
    };
    let check = |name: &str| {
        assert_eq!(ui.global::<BrowseData>().get_title().as_str(), name);
        assert!(ui.global::<BrowseData>().get_query().is_empty());
        assert!(!ui.global::<BrowseData>().get_searching());
    };
    search();
    click(5);
    click(7);
    assert_eq!(browse.get_query().as_str(), "North");
    click(9);
    check("Recently Added › Television › Drama");
    search();
    if restore {
        // Inspecting another branch leaves the query and return destination intact.
        click(0);
        assert!(browse.get_movies_open());
        assert!(browse.get_searching());
        click_at(671., 76.);
        check("Recently Added › Television › Drama");
        assert!(!browse.get_movies_open());
        assert_eq!(browse.get_group(), 3);
        assert_eq!(browse.get_recent_section(), 2);

        // A pending edit still shows the TV selection. Expanding an empty
        // Movies section under the same heading must not show its empty state.
        browse.set_recent_movie_count(0);
        browse.set_recent_movie_genres(ModelRc::default());
        browse.set_query("pending".into());
        click_at(79., 268.);
        assert_eq!(browse.get_recent_section(), 1);
        assert!(!browse.get_searching());
        assert!(browse.get_empty_branch_title().is_empty());
        click_at(671., 76.);
        check("Recently Added › Television › Drama");
        assert_eq!(browse.get_recent_section(), 2);
        assert!(browse.get_empty_branch_title().is_empty());

        // A count change while searching still applies on return.
        search();
        click_at(79., 238.);
        assert_eq!(browse.get_group(), 0);
        browse.set_recent_tv_count(0);
        browse.set_recent_tv_genres(ModelRc::default());
        click_at(671., 76.);
        check("Recently Added › Television › Drama");
        assert_eq!(browse.get_group(), 3);
        assert_eq!(browse.get_recent_section(), 2);
        assert_eq!(
            browse.get_empty_branch_title().as_str(),
            "No episodes added in the last 30 days"
        );

        // Top-level All is a destination too. A normal collapse still clears it.
        click_at(79., 88.);
        check("");
        click_at(79., 118.);
        check("Movies › All");
        search();
        click_at(79., 178.);
        assert!(browse.get_tv_open());
        click_at(671., 76.);
        check("Movies › All");
        assert!(browse.get_movies_open());
        assert!(!browse.get_tv_open());
        click_at(79., 88.);
        check("");

        // The selected genre was visible without scrolling. If the window
        // shrinks while searching, All should still sit just above Drama.
        browse.set_recent_tv_count(2);
        browse.set_recent_tv_genres(list());
        click_at(79., 238.);
        assert_eq!(browse.get_recent_section(), 2);
        click_at(79., 358.);
        check("Recently Added › Television › Drama");
        search();
        click_at(79., 88.);
        library.set_libraries(ModelRc::new(VecModel::from(vec![
            SidebarLibraryItem::default();
            9
        ])));
        window.set_size(slint::PhysicalSize::new(1152, 540));
        click_at(671., 76.);
        check("Recently Added › Television › Drama");
        click_at(79., 201.);
        check("Recently Added › Television › All");
        ui.hide().unwrap();
        return;
    }
    // Enter in the search box must not discard the search.
    click_at(321., 76.);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    assert!(browse.get_searching());
    assert_eq!(browse.get_query().as_str(), "North");
    let mut click = |row: usize| click_at(79., (88 + row * 30) as f32);
    click(9);
    check("Recently Added › Television › Drama");
    search();
    click(6);
    assert!(browse.get_searching());
    click(7);
    check("Recently Added › Movies › All");
    search();
    click(0);
    assert!(browse.get_searching());
    click(2);
    check("Movies › Drama");
    click(0);
    for (row, label) in [
        (4, "Continue Watching"),
        (6, "Unmatched"),
        (7, "Missing Ratings"),
    ] {
        search();
        click(row);
        check(label);
    }
    // Even a newer edit waiting for its debounce must yield to an explicit choice.
    browse.set_query("pending".into());
    click(4);
    check("Continue Watching");
    ui.hide().unwrap();
}

#[test]
fn empty_browse_sections_offer_only_choices_the_sidebar_contains() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let browse = ui.global::<BrowseData>();
    browse.set_movies_open(true);
    let expect = |title: &str| {
        assert_eq!(
            ui.global::<BrowseData>().get_empty_branch_title().as_str(),
            title
        )
    };
    expect("No movies in this library");
    browse.set_movie_count(1);
    expect("");
    browse.set_movies_open(false);
    browse.set_tv_open(true);
    expect("No TV shows in this library");
    browse.set_series_count(1);
    expect("");
    browse.set_tv_open(false);
    for (section, unwatched, watched) in [
        (1, "All movies are watched", "No movies watched yet"),
        (2, "All episodes are watched", "No episodes watched yet"),
    ] {
        browse.set_unwatched_section(section);
        browse.set_watched_section(section);
        for (group, title) in [(1, unwatched), (2, watched)] {
            browse.set_group(group);
            expect(title);
            browse.set_tab(4 + section);
            browse.set_filter(group);
            browse.set_title("All".into());
            expect(title);
            browse.set_searching(true);
            expect("");
            browse.set_searching(false);
            browse.set_tab(7);
            browse.set_filter(0);
            browse.set_title("Continue Watching".into());
            expect("");
            browse.set_tab(0);
            browse.set_title("".into());
        }
    }
    browse.set_watched_tv_count(1);
    expect("");
}

#[test]
fn recently_added_empty_branch_respects_the_active_view_after_expiry() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let browse = ui.global::<BrowseData>();
    browse.set_group(3);
    for (section, tab) in [(1, 1), (1, 5), (2, 2), (2, 6)] {
        browse.set_recent_section(section);
        browse.set_tab(tab);
        browse.set_filter(3);
        browse.set_title("Recently Added".into());
        browse.set_recent_movie_count(i32::from(section == 2));
        browse.set_recent_tv_count(i32::from(section == 1));
        assert!(!browse.get_empty_branch_title().is_empty());
        browse.set_searching(true);
        assert!(browse.get_empty_branch_title().is_empty());
        browse.set_searching(false);
        browse.set_recent_movie_count(1);
        browse.set_recent_tv_count(1);
        assert!(browse.get_empty_branch_title().is_empty());
        browse.set_recent_movie_count(0);
        browse.set_recent_tv_count(0);
        browse.set_filter(0);
        browse.set_tab(7);
        browse.set_title("Continue Watching".into());
        assert!(browse.get_empty_branch_title().is_empty());
        browse.set_title("".into());
        assert!(!browse.get_empty_branch_title().is_empty());
    }
}

#[test]
fn recently_added_selection_uses_its_own_genres_and_clears_on_a_library_switch() {
    let _window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let browse = ui.global::<BrowseData>();
    browse.set_tab(2);
    browse.set_filter(3);
    browse.set_genre("épopée".into());
    let mut counts = shelf::GenreCounts {
        movies: vec![("épopée".into(), 8)],
        television: vec![("Épopée".into(), 1)],
    };
    sync_genre_selection(&ui, &counts, false);
    assert_eq!(
        view_scope(&ui, 10).1.title(),
        "Recently Added › Television › Épopée"
    );
    counts.television.clear();
    // Expiry can leave an empty view in this library. A matching movie
    // genre in a different library must never stand in for a TV genre.
    sync_genre_selection(&ui, &counts, false);
    assert_eq!(browse.get_tab(), 2);
    sync_genre_selection(&ui, &counts, true);
    assert_eq!(view_scope(&ui, 10).1, Scope::Nothing);
    assert_eq!(browse.get_filter(), 0);
    assert!(browse.get_genre().is_empty());
}

#[test]
fn statistics_show_only_storage_and_ignore_media_counts() {
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    ui.show().unwrap();
    const HEIGHT: usize = 600;
    const BAR: usize = 46;
    let browse = ui.global::<BrowseData>();
    let statistics = ui.global::<StatisticsData>();
    for (width, sidebar, shelf) in [
        (900_usize, 194, true),
        (1152, 245, false),
        (1440, 245, true),
        (900, 194, false),
    ] {
        browse.set_shelf_view(shelf);
        window.set_size(slint::PhysicalSize::new(width as u32, HEIGHT as u32));
        let render = || {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            let mut pixels = vec![slint::Rgb8Pixel::default(); HEIGHT * width];
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, width);
            });
            pixels
        };
        let first = sidebar + 130;
        let mut before = render();
        // Browse and the empty-state messages still use media counts. A
        // change to any one of them must leave the entire footer untouched.
        let count = if browse.get_movie_count() == 1 {
            1_000_000
        } else {
            1
        };
        for field in 0..3 {
            match field {
                0 => browse.set_movie_count(count),
                1 => browse.set_series_count(count),
                _ => browse.set_episode_count(count),
            }
            let after = render();
            for y in HEIGHT - BAR..HEIGHT {
                let strip = y * width + sidebar..(y + 1) * width;
                assert_eq!(
                    before[strip.clone()],
                    after[strip],
                    "media count {field} changed the footer at width {width}"
                );
            }
            before = after;
        }
        let middle = first + (width - first) / 2;
        for (i, name) in ["Movies Size", "Television Size", "Total Size"]
            .into_iter()
            .enumerate()
        {
            match i {
                0 => {
                    statistics.set_movies_size(if count == 1 { "1023.99 GB" } else { "0 B" }.into())
                }
                1 => statistics
                    .set_television_size(if count == 1 { "1023.99 GB" } else { "—" }.into()),
                _ => {
                    statistics.set_total_size(if count == 1 { "2.00 TB" } else { "≥ 1 KB" }.into())
                }
            }
            let after = render();
            let (left, right, top, bottom) = match i {
                0 => (first, middle, 0, BAR / 2),
                1 => (first, middle, BAR / 2, BAR),
                _ => (middle, width, BAR / 4, BAR - BAR / 4),
            };
            let mut changed = false;
            for y in HEIGHT - BAR..HEIGHT {
                for x in sidebar..width {
                    let index = y * width + x;
                    if before[index] != after[index] {
                        assert!(
                            (left..right).contains(&x)
                                && (top..bottom).contains(&(y + BAR - HEIGHT)),
                            "{name} changed the wrong cell at ({x}, {y}) in a {width} px window"
                        );
                        changed = true;
                    }
                }
            }
            assert!(changed, "{name} did not update");
            before = after;
        }
    }
    ui.hide().unwrap();
}

#[test]
fn libraries_remain_clickable_beside_the_shelf_and_list_statistics() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let items: Vec<_> = (1..=18)
        .map(|index| SidebarLibraryItem {
            name: format!("Library {index}").into(),
            path: format!(r"D:\Library {index}").into(),
            is_active: index == 18,
        })
        .collect();
    let library = ui.global::<LibraryData>();
    library.set_libraries(ModelRc::new(VecModel::from(items)));
    library.set_active_index(17);
    library.set_opened(true);
    let selected = Rc::new(RefCell::new(SharedString::default()));
    let received = selected.clone();
    library.on_select(move |path| *received.borrow_mut() = path);
    ui.show().unwrap();
    // A full folder list reaches into the same bottom 46 pixels as the
    // statistics strip. A full-width footer would intercept these clicks.
    for shelf in [true, false] {
        ui.global::<BrowseData>().set_shelf_view(shelf);
        window.set_size(slint::PhysicalSize::new(1152, 768));
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![slint::Rgb8Pixel::default(); 1152 * 768];
                renderer.render(&mut pixels, 1152);
            });
        }
        let position = slint::LogicalPosition::new(70., 726.);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(selected.take().as_str(), r"D:\Library 18");
    }
    ui.hide().unwrap();
}

#[test]
fn information_pages_ignore_the_wheel_and_long_seasons_keep_episode_actions_on_the_right_file() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    paging::register(&ui);
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(900, 470));

    let render = || {
        let size = ui.window().size();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
        }
        pixels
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
        slint::platform::update_timers_and_animations();
    };
    let check_wheel = || {
        let _ = render();
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            // Park the pointer in the left margin so no tooltip opens mid-comparison.
            position: slint::LogicalPosition::new(30., 150.),
        });
        // Let the Fluent hover/focus transitions settle after changing views.
        let _ = render();
        std::thread::sleep(std::time::Duration::from_millis(220));
        let before = render();
        for x in [88., 525.] {
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(x, 315.),
                delta_x: 0.,
                delta_y: -220.,
            });
        }
        let after = render();
        // Only compare the dialog, ignoring any animation behind the scrim.
        for y in 64..446 {
            let area = y * 900 + 24..y * 900 + 876;
            assert!(
                before[area.clone()] == after[area],
                "the wheel moved the page at y={y}"
            );
        }
    };
    let weak = ui.as_weak();
    let actions = ui.global::<ItemActions>();
    actions.on_toggle_watched(move |key| {
        let ui = weak.upgrade().unwrap();
        let details_page = ui.global::<DetailsData>();
        let mut details = details_page.get_state();
        assert_eq!(key, details.record_key);
        details.watched = !details.watched;
        details_page.set_state(details);
    });
    let text = (1..=90)
        .map(|n| format!("The train reaches station {n}. "))
        .collect::<String>();
    let details_data = ui.global::<DetailsData>();
    for episode in [false, true] {
        details_data.set_technical(TechnicalInfo::default());
        details_data.set_state(DetailsState {
            visible: true,
            is_episode: episode,
            record_key: if episode { "show" } else { "film" }.into(),
            headline: "Winter Express".into(),
            show_line: if episode {
                "Crossings (S01E01, 2019)"
            } else {
                ""
            }
            .into(),
            plot: text.as_str().into(),
            genre: "Adventure".into(),
            file_size: "12.00 GB".into(),
            imdb_rating: "8.1".into(),
            ..Default::default()
        });
        // Changing the size and genre should affect only the right ends of
        // the title and ratings rows. A missing genre leaves no empty row.
        let header = details_data.get_state();
        let before = render();
        details_data.set_state(DetailsState {
            file_size: "640 MB".into(),
            genre: Default::default(),
            ..header.clone()
        });
        let after = render();
        let changed = |y: usize| {
            let start = y * 900 + 690;
            before[start..start + 174] != after[start..start + 174]
        };
        let ratings_y = if episode { 134 } else { 112 };
        assert!((78..100).any(changed));
        assert!((ratings_y..ratings_y + 22).any(changed));
        assert!((ratings_y + 30..405).all(|y| !changed(y)));
        // The measured size wins over the stored value, including after
        // watched and title updates rebuild the page. Compare the pixels
        // with the same value supplied directly by the catalogue.
        details_data.set_state(header.clone());
        details_data.set_technical(TechnicalInfo {
            file_size: "640 MB".into(),
            ..Default::default()
        });
        let measured = render();
        let title_band = |y: usize| y * 900 + 690..y * 900 + 864;
        assert!((78..100).all(|y| measured[title_band(y)] == after[title_band(y)]));
        let mut refreshed = header.clone();
        refreshed.file_size = "—".into();
        refreshed.watched = true;
        details_data.set_state(refreshed);
        let marked = render();
        assert!((78..100).all(|y| marked[title_band(y)] == measured[title_band(y)]));
        details_data.set_technical(TechnicalInfo::default());
        details_data.set_state(header);
        check_wheel();
        let first = render();
        click(802., 404.);
        let second = render();
        // The text itself changes, not just the focus ring or the page counter.
        assert!(
            (243..340).any(
                |y| first[y * 900 + 300..y * 900 + 825] != second[y * 900 + 300..y * 900 + 825]
            )
        );
        click(702., 404.);
        let back = render();
        assert!(
            (243..340)
                .all(|y| first[y * 900 + 300..y * 900 + 825] == back[y * 900 + 300..y * 900 + 825])
        );
        // A multi-paragraph plot must stay below the title and ratings.
        // Both rendered views have the same file, controls and measurements.
        details_data.set_technical(TechnicalInfo {
            rows: ModelRc::new(VecModel::from(
                (1..=10)
                    .map(|i| TechnicalRow {
                        label: format!("Field {i}").into(),
                        value: format!("Value {i}").into(),
                    })
                    .collect::<Vec<_>>(),
            )),
            ..Default::default()
        });
        let overview = render();
        let mut paragraphs = details_data.get_state();
        paragraphs.plot = text.replace(". ", ".\n\n").into();
        details_data.set_state(paragraphs);
        check_wheel();
        let wrapped = render();
        let rows = |y: usize| y * 900 + 280..y * 900 + 848;
        let body_top = if episode { 174 } else { 152 };
        assert!(
            (0..body_top).all(|y| overview[rows(y)] == wrapped[rows(y)]),
            "plot text overlapped the heading"
        );
        assert!((body_top..240).any(|y| overview[rows(y)] != wrapped[rows(y)]));
        assert!((290..434).all(|y| overview[rows(y)] == wrapped[rows(y)]));
        click(790., 91.); // Former checkbox position in the title.
        assert!(!details_data.get_state().watched);
        for expected in [true, false] {
            click(120., 223.); // Directly below Play.
            let changed = render();
            assert_eq!(details_data.get_state().watched, expected);
            assert!(details_data.get_state().visible);
            assert!((body_top..434).all(|y| changed[rows(y)] == wrapped[rows(y)]));
        }
        click(120., 418.);
        assert!(!details_data.get_state().visible);
        let _ = render();
    }

    let series = ui.global::<SeriesData>();
    series.set_rows(ModelRc::new(VecModel::from(
        (1..=13)
            .map(|i| CatalogRow {
                kind: 3,
                record_key: format!("e{i}").into(),
                episode_label: format!("Episode {i}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    let tabs = ModelRc::new(VecModel::from(vec![
        SharedString::from("Season 1"),
        SharedString::from("Season 2"),
    ]));
    series.set_state(SeriesPanelState {
        visible: true,
        cover_key: "series:one".into(),
        title: "Crossings".into(),
        plot: text.into(),
        tabs: tabs.clone(),
        tab_labels: tabs,
        ..Default::default()
    });
    let watch_key = Rc::new(RefCell::new(SharedString::default()));
    let watched = watch_key.clone();
    actions.on_toggle_watched(move |key| *watched.borrow_mut() = key);
    let weak = ui.as_weak();
    series.on_file_chosen(move || {
        let ui = weak.upgrade().unwrap();
        let series_page = ui.global::<SeriesData>();
        let key = series_page.get_selected_file();
        if key.is_empty() {
            series_page.set_technical(TechnicalInfo::default());
            return;
        }
        series_page.set_technical(TechnicalInfo {
            note: key.clone(),
            file_size: Default::default(),
            rows: ModelRc::new(VecModel::from(
                (1..=11)
                    .map(|i| TechnicalRow {
                        label: format!("Field {i}").into(),
                        value: format!("{key} value {i}").into(),
                    })
                    .collect::<Vec<_>>(),
            )),
        });
    });
    let picked = Rc::new(RefCell::new(SharedString::default()));
    let received = picked.clone();
    actions.on_open_details(move |key| *received.borrow_mut() = key);
    check_wheel();
    // At minimum size the list fits two full rows and part of a third. Scroll in pixels
    // and verify that the header, side rail and selected file stay put.
    let scroll = |x, y, distance| {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(x, y),
            delta_x: 0.,
            delta_y: distance,
        });
        // Keep a tooltip from covering the list during the pixel check.
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(30., 150.),
        });
        let _ = render();
        std::thread::sleep(std::time::Duration::from_millis(220));
        render()
    };
    click(283., 182.);
    check_wheel();
    let initial = render();
    for (x, y) in [(120., 180.), (420., 132.), (420., 153.), (420., 388.)] {
        let fixed = scroll(x, y, -120.);
        for line in 155..310 {
            let strip = line * 900 + 264..line * 900 + 864;
            assert!(
                initial[strip.clone()] == fixed[strip],
                "list changed at line {line} after wheel at ({x}, {y})"
            );
        }
    }
    let moved = scroll(380., 182., -30.);
    assert!((169..300).any(|y| {
        let strip = y * 900 + 275..y * 900 + 500;
        initial[strip.clone()] != moved[strip]
    }));
    for y in 64..446 {
        let end = if (155..310).contains(&y) { 260 } else { 876 };
        let strip = y * 900 + 24..y * 900 + end;
        assert!(
            initial[strip.clone()] == moved[strip],
            "outside list at {y}"
        );
    }
    assert_eq!(series.get_selected_file().as_str(), "e1");
    assert_eq!(series.get_technical().note.as_str(), "e1");
    // Half a row brings episode two under the same pointer with no page turn.
    click(283., 202.);
    assert_eq!(series.get_selected_file().as_str(), "e2");
    let _ = scroll(380., 182., 30.);
    for number in 1..=13 {
        let y = match number {
            12 => 216.,
            13 => 278.,
            _ => 182.,
        };
        click(283., y);
        let _ = render();
        assert_eq!(series.get_selected_file().as_str(), format!("e{number}"));
        assert_eq!(series.get_technical().note.as_str(), format!("e{number}"));
        assert!(watch_key.borrow().is_empty());
        if number == 1 {
            click(580., y);
            assert_eq!(watch_key.take().as_str(), "e1");
            assert_eq!(series.get_selected_file().as_str(), "e1");
        }
        click(804., y);
        assert_eq!(picked.take().as_str(), format!("e{number}"));
        if number < 13 {
            let _ = scroll(380., 182., -60.);
            assert_eq!(series.get_selected_file().as_str(), format!("e{number}"));
        }
    }
    click(100., 250.);
    check_wheel();
    click(100., 250.);
    let _ = render();
    click(804., 278.);
    assert_eq!(picked.take().as_str(), "e13");
    click(804., 216.);
    assert_eq!(picked.take().as_str(), "e12");
    assert_eq!(series.get_selected_file().as_str(), "e13");
    let mut season = series.get_state();
    season.tab_index = 1;
    series.set_state(season);
    let _ = render();
    click(804., 183.);
    assert_eq!(picked.take().as_str(), "e1");
    // Page keys leave the list in place. The wheel moves the list without
    // changing the episode chosen for technical details.
    click(283., 182.);
    let press = |key: slint::platform::Key| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        let _ = render();
    };
    use slint::platform::Key;
    press(Key::PageDown);
    click(804., 182.);
    assert_eq!(picked.take().as_str(), "e1");
    let _ = scroll(380., 182., -300.);
    press(Key::PageUp);
    click(804., 182.);
    assert_eq!(picked.take().as_str(), "e6");
    let _ = scroll(380., 182., 300.);
    click(804., 182.);
    assert_eq!(picked.take().as_str(), "e1");
    assert_eq!(series.get_selected_file().as_str(), "e1");
    // Moving the highlight between two visible rows must leave watched
    // status unchanged. The former checkbox area is part of the row.
    window.set_size(slint::PhysicalSize::new(1152, 840));
    let _ = render();
    click(289., 193.);
    let first = render();
    assert_eq!(series.get_selected_file().as_str(), "e1");
    click(289., 253.);
    let second = render();
    assert_eq!(series.get_selected_file().as_str(), "e2");
    assert_eq!(series.get_technical().note.as_str(), "e2");
    for y in [193, 253] {
        assert!((y - 8..y + 8).any(|line| {
            let start = line * 1152 + 575;
            first[start..start + 15] != second[start..start + 15]
        }));
    }
    // A different episode can open over a selected file. On a tall window,
    // the bottom of the series card would otherwise show through the scrim.
    click(1040., 193.);
    assert_eq!(picked.take().as_str(), "e1");
    let mut details = details_data.get_state();
    details.visible = true;
    details.record_key = "e1".into();
    details_data.set_state(details.clone());
    let covered = render();
    let report = series.get_technical();
    series.set_technical(TechnicalInfo::default());
    let blank = render();
    for y in 760..810 {
        let band = y * 1152 + 54..y * 1152 + 1098;
        assert!(covered[band.clone()] == blank[band]);
    }
    series.set_technical(report);
    details.visible = false;
    details_data.set_state(details);
    let restored = render();
    assert_eq!(series.get_selected_file().as_str(), "e2");
    for y in 760..810 {
        let band = y * 1152 + 54..y * 1152 + 1098;
        assert!(second[band.clone()] == restored[band]);
    }
    click(289., 253.);
    let _ = render();
    assert_eq!(series.get_selected_file().as_str(), "e2");
    let mut season = series.get_state();
    season.tab_index = 0;
    series.set_state(season);
    let _ = render();
    assert!(series.get_selected_file().is_empty());
    assert_eq!(series.get_technical().rows.row_count(), 0);
    assert!(watch_key.borrow().is_empty());
    ui.hide().unwrap();
}

#[test]
fn opening_a_late_episode_reveals_it_once_without_selecting_or_playing_it() {
    check_late_episode(LateEpisodeChange::Watched);
}

#[test]
fn a_replacement_at_the_same_path_retires_the_previous_episode_button() {
    let key = "Meadow/Meadow.S02E15.mkv";
    let path = Path::new(key);
    let parsed = parser::parse_video_path(path, None);
    let fp = models::FileFingerprint {
        size_bytes: 1024,
        modified_unix_secs: 1,
        object: Some([1, 12]),
        ..Default::default()
    };
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(
        key.into(),
        omdb::unmatched_record(&parsed, FileFacts::new(path, fp), 0),
    );
    let rows = VecModel::from(vec![CatalogRow {
        record_key: key.into(),
        ..Default::default()
    }]);
    let previous = vec![SelectedVideo::capture(&catalog, key)];
    catalog
        .entries
        .get_mut(key)
        .unwrap()
        .set_fingerprint(fp.with_object(Some([1, 13])));
    rebind_episode_rows(&rows, previous, &catalog, &merge::MergeSummary::default());
    assert_eq!(rows.row_count(), 0);
}

#[test]
fn late_episode_navigation_survives_a_verified_folder_move() {
    check_late_episode(LateEpisodeChange::Moved);
}

#[test]
fn late_episode_navigation_survives_the_show_learning_its_year() {
    check_late_episode(LateEpisodeChange::Regrouped);
}

#[test]
fn late_episode_navigation_survives_new_episodes_at_the_end_of_the_season() {
    check_late_episode(LateEpisodeChange::Appended);
}

enum LateEpisodeChange {
    Watched,
    Moved,
    Regrouped,
    Appended,
}

fn check_late_episode(change: LateEpisodeChange) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let appended = matches!(change, LateEpisodeChange::Appended);
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(900, 540));
    let draw = || {
        let mut pixels = vec![slint::Rgb8Pixel::default(); 900 * 540];
        for _ in 0..4 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 900);
            });
        }
    };
    let info = |y| {
        let position = slint::LogicalPosition::new(804., y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        draw();
    };
    let opened = Rc::new(RefCell::new(String::new()));
    let picked = opened.clone();
    let actions = ui.global::<ItemActions>();
    actions.on_open_details(move |key| *picked.borrow_mut() = key.to_string());
    actions.on_toggle_watched(|_| panic!("opening a season must not mark an episode watched"));
    actions.on_play(|_| panic!("opening a season must not start playback"));
    let tabs = ModelRc::new(VecModel::from(vec![
        SharedString::from("Season 1"),
        "Season 2".into(),
    ]));
    let episode = |n: usize| CatalogRow {
        kind: 3,
        record_key: format!("e{n}").into(),
        episode_label: format!("Episode {n}").into(),
        episode_position: format!("S02E{n:02}").into(),
        detail: format!("Signal.Ridge.S02E{n:02}.mkv").into(),
        imdb_rating: "7.6".into(),
        ..Default::default()
    };
    let episode_rows = Rc::new(VecModel::from((1..=20).map(episode).collect::<Vec<_>>()));
    let series = ui.global::<SeriesData>();
    series.set_rows(ModelRc::from(episode_rows.clone()));
    series.set_state(SeriesPanelState {
        visible: true,
        title: "Signal Ridge".into(),
        cover_key: "series:one".into(),
        tab_index: 1,
        tab_labels: tabs.clone(),
        tabs,
        ..Default::default()
    });
    series.set_reveal_row(14);
    draw();
    assert_eq!(series.get_reveal_row(), -1);
    assert!(series.get_selected_file().is_empty());
    assert!(opened.borrow().is_empty());
    // A forward jump scrolls just enough to show the entire target row
    // at the lower edge. At 900 × 540 the bottom button is centred at y=335.
    info(335.);
    assert_eq!(opened.take(), "e15");
    // Keep the same file under the pointer when watched status and ratings
    // change behind Episode Info.
    let details_page = ui.global::<DetailsData>();
    let mut details = details_page.get_state();
    details.record_key = "e15".into();
    details.visible = true;
    details_page.set_state(details.clone());
    draw();
    let mut refreshed: Vec<_> = episode_rows.iter().collect();
    refreshed[14].watched = true;
    refreshed[14].imdb_rating = "8.1".into();
    let moved = matches!(change, LateEpisodeChange::Moved);
    let destination = if moved { "Season 02/e15" } else { "e15" };
    if moved {
        let mut catalog = AxonDirectoryCatalog::default();
        for (index, row) in refreshed.iter().enumerate() {
            let path = Path::new(row.detail.as_str());
            let parsed = parser::parse_video_path(path, None);
            let facts = FileFacts::new(
                path,
                models::FileFingerprint {
                    size_bytes: 1024,
                    modified_unix_secs: 1,
                    object: Some([1, index as u64 + 1]),
                    ..Default::default()
                },
            );
            catalog.entries.insert(
                row.record_key.to_string(),
                omdb::unmatched_record(&parsed, facts, 0),
            );
        }
        let previous = refreshed
            .iter()
            .map(|row| SelectedVideo::capture(&catalog, &row.record_key))
            .collect();
        let mut summary = merge::MergeSummary::default();
        let mut record = catalog.entries.remove("e15").unwrap();
        let fp = *record.fingerprint();
        record.set_file_path(destination.into());
        catalog.entries.insert(destination.into(), record);
        summary.relocated.insert(
            "e15".into(),
            merge::Relocation {
                key: destination.into(),
                before: fp,
                after: fp,
            },
        );
        rebind_episode_rows(&episode_rows, previous, &catalog, &summary);
        refreshed[14].record_key = destination.into();
        details.record_key = destination.into();
        details_page.set_state(details.clone());
    }
    if appended {
        refreshed.push(episode(21));
    }
    refresh_episode_rows(&episode_rows, refreshed);
    let mut panel = series.get_state();
    panel.title = "Signal Ridge (2022)".into();
    if matches!(change, LateEpisodeChange::Regrouped) {
        panel.cover_key = "series:year".into();
    }
    series.set_state(panel);
    draw();
    details.visible = false;
    details_page.set_state(details);
    draw();
    assert!(episode_rows.row_data(14).unwrap().watched);
    assert_eq!(
        episode_rows.row_data(14).unwrap().imdb_rating.as_str(),
        "8.1"
    );
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    draw();
    assert!(opened.borrow().is_empty());
    info(335.);
    assert_eq!(opened.take(), destination);
    info(275.);
    assert_eq!(opened.take(), "e14");
    // The final row is still reachable when it cannot scroll to the top.
    let last = if appended { 21 } else { 20 };
    assert_eq!(episode_rows.row_count(), last);
    series.set_reveal_row((last - 1) as i32);
    draw();
    info(335.);
    assert_eq!(opened.take(), format!("e{last}"));
    assert!(series.get_selected_file().is_empty());
}

#[test]
fn season_tabs_and_episode_rows_choose_only_one_file() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(1152, 840));
    let draw = || {
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                let size = ui.window().size();
                let mut pixels =
                    vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
                renderer.render(&mut pixels, size.width as usize);
            });
        }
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
        draw();
    };
    let press = |key: Key| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        draw();
    };
    let labels = |count| {
        ModelRc::new(VecModel::from(
            (1..=count)
                .map(|n| SharedString::from(format!("Season {n}")))
                .collect::<Vec<_>>(),
        ))
    };
    let series = ui.global::<SeriesData>();
    series.set_state(SeriesPanelState {
        visible: true,
        title: "North".into(),
        cover_key: "series:north".into(),
        tabs: labels(2),
        tab_labels: labels(2),
        ..Default::default()
    });
    let weak = ui.as_weak();
    series.on_tab_chosen(move |index| {
        let ui = weak.upgrade().unwrap();
        let series_page = ui.global::<SeriesData>();
        let mut panel = series_page.get_state();
        assert!((0..panel.tabs.row_count() as i32).contains(&index));
        panel.tab_index = index;
        series_page.set_state(panel);
    });
    let calls = Rc::new(RefCell::new(Vec::new()));
    let log = calls.clone();
    let weak = ui.as_weak();
    series.on_file_chosen(move || {
        let ui = weak.upgrade().unwrap();
        let series_data = ui.global::<SeriesData>();
        let key = series_data.get_selected_file();
        log.borrow_mut().push(key.to_string());
        if key.is_empty() {
            series_data.set_technical(TechnicalInfo::default());
            return;
        }
        // A completed read always includes at least the measured file size.
        series_data.set_technical(TechnicalInfo {
            note: key,
            rows: ModelRc::new(VecModel::from(vec![TechnicalRow {
                label: "File Size".into(),
                value: "1.29 GiB".into(),
            }])),
            ..Default::default()
        });
    });
    series.set_rows(ModelRc::new(VecModel::from(
        (1..=2)
            .map(|n| CatalogRow {
                kind: 3,
                record_key: format!("e{n}").into(),
                episode_label: format!("Episode {n}").into(),
                episode_position: format!("S01E0{n}").into(),
                detail: format!("North {n}.mkv").into(),
                imdb_rating: "7.6".into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    let action = Rc::new(RefCell::new(String::new()));
    let picked = action.clone();
    let actions = ui.global::<ItemActions>();
    actions.on_toggle_watched(move |key| *picked.borrow_mut() = format!("watched {key}"));
    let picked = action.clone();
    actions.on_play(move |key| *picked.borrow_mut() = format!("play {key}"));
    let picked = action.clone();
    actions.on_menu_chosen(move |key, command| *picked.borrow_mut() = format!("{command} {key}"));
    let picked = action.clone();
    actions.on_open_details(move |key| *picked.borrow_mut() = format!("info {key}"));
    draw();
    // Number, title, filename, rating and empty row space are all selectable.
    for (x, y, expected) in [
        (292., 185., "e1"),
        (351., 246., "e2"),
        (366., 206., "e1"),
        (765., 245., "e2"),
        (650., 196., "e1"),
    ] {
        click(x, y);
        assert_eq!(series.get_selected_file().as_str(), expected, "{x}, {y}");
        assert_eq!(series.get_technical().note.as_str(), expected);
    }
    click(380., 186.);
    assert_eq!(calls.borrow().len(), 5, "the same row should stay selected");
    for (x, command) in [
        (841., "watched"),
        (927., "play"),
        (977., "fix"),
        (1042., "info"),
    ] {
        click(x, 253.);
        assert_eq!(action.take(), format!("{command} e2"));
        assert_eq!(series.get_selected_file().as_str(), "e1");
    }
    click(289., 193.);
    assert_eq!(series.get_selected_file().as_str(), "e1");
    // Tab goes through the row's buttons and on to the next row. Enter and Space press them.
    for command in ["watched", "play", "fix", "info"] {
        press(Key::Tab);
        for key in [Key::Return, Key::Space] {
            press(key);
            assert_eq!(action.take(), format!("{command} e1"));
        }
        assert_eq!(series.get_selected_file().as_str(), "e1");
    }
    press(Key::Tab);
    press(Key::Return);
    assert_eq!(series.get_selected_file().as_str(), "e2");
    press(Key::Space);
    assert_eq!(calls.borrow().len(), 6, "the same row should stay selected");
    click(289., 253.);
    assert_eq!(series.get_selected_file().as_str(), "e2");
    assert_eq!(calls.borrow().len(), 6);
    assert!(action.borrow().is_empty());
    // A failed read leaves the row selected but has no measurements.
    series.set_technical(TechnicalInfo {
        note: "File not found".into(),
        ..Default::default()
    });
    draw();
    click(289., 253.);
    assert_eq!(series.get_selected_file().as_str(), "e2");
    assert_eq!(&calls.borrow()[6..], &["e2"]);
    assert_eq!(series.get_technical().rows.row_count(), 1);
    click(289., 253.);
    assert_eq!(calls.borrow().len(), 7, "a successful retry is reusable");
    assert!(action.borrow().is_empty());
    click(479., 145.);
    assert_eq!(series.get_state().tab_index, 1);
    assert!(series.get_selected_file().is_empty());
    click(345., 145.);
    assert_eq!(series.get_state().tab_index, 0);
    // A long list stays on one line, with the current season in view.
    let mut panel = series.get_state();
    panel.tabs = labels(27);
    panel.tab_labels = labels(27);
    series.set_state(panel);
    window.set_size(slint::PhysicalSize::new(900, 470));
    draw();
    let next_season = || {
        let button = place_of(&ui, "Next season").center();
        click(button.x, button.y);
    };
    click(362., 134.);
    assert_eq!(series.get_state().tab_index, 0);
    next_season();
    assert_eq!(series.get_state().tab_index, 1);
    // The arrow keys go from season to season and stop at the first.
    for (key, index) in [
        (Key::LeftArrow, 0),
        (Key::LeftArrow, 0),
        (Key::RightArrow, 1),
        (Key::Home, 1),
    ] {
        press(key);
        assert_eq!(series.get_state().tab_index, index);
    }
    click(283., 134.);
    assert_eq!(series.get_state().tab_index, 0);
    next_season();
    assert_eq!(series.get_state().tab_index, 1);
    next_season();
    assert_eq!(series.get_state().tab_index, 2);
    click(540., 134.);
    assert_eq!(series.get_state().tab_index, 3);
    click(399., 183.);
    assert_eq!(series.get_selected_file().as_str(), "e1");
    ui.hide().unwrap();
}

#[test]
fn search_and_fix_match_accept_text_shortcuts_and_enter() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let (window, clipboard) = offscreen_window_with_clipboard();
    let ui = MainWindow::new().unwrap();
    ui.global::<LibraryData>().set_opened(true);
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(960, 720));
    let draw = || {
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![slint::Rgb8Pixel::default(); 960 * 720];
                renderer.render(&mut pixels, 960);
            });
        }
    };
    let pointer = |x, y, button| {
        let position = slint::LogicalPosition::new(x, y);
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        draw();
    };
    let click = |x, y| pointer(x, y, PointerEventButton::Left);
    let type_key = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let type_text = |s: &str| {
        for c in s.chars() {
            type_key(c.to_string().into());
        }
    };
    let shortcut = |letter: &str| {
        let text: SharedString = Key::Control.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        type_key(letter.into());
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    draw();
    click(321., 75.);
    type_text("West End");
    let browse = ui.global::<BrowseData>();
    assert_eq!(browse.get_query().as_str(), "West End");
    shortcut("a");
    type_text("North");
    assert_eq!(browse.get_query().as_str(), "North");
    // Copied and cut text comes back wherever it is pasted.
    shortcut("a");
    shortcut("c");
    shortcut("x");
    assert!(browse.get_query().is_empty());
    shortcut("v");
    shortcut("v");
    assert_eq!(browse.get_query().as_str(), "NorthNorth");
    shortcut("a");
    type_text("West End");
    type_key(Key::Return.into());
    assert_eq!(browse.get_query().as_str(), "West End");

    let searches = Rc::new(RefCell::new(Vec::new()));
    let log = searches.clone();
    let rematch = ui.global::<RematchData>();
    rematch.on_search(move |title, year| log.borrow_mut().push((title, year)));
    let applied = Rc::new(RefCell::new(SharedString::default()));
    let id = applied.clone();
    rematch.on_apply(move |_, chosen| {
        *id.borrow_mut() = chosen;
        true
    });
    rematch.set_subject("West End".into());
    rematch.set_shown(true);
    draw();
    click(260., 228.);
    type_text("West End");
    type_key(Key::Return.into());
    assert_eq!(rematch.get_query().as_str(), "West End");
    let title_only = vec![("West End".into(), "".into())];
    assert_eq!(searches.take(), title_only);
    click(715., 228.);
    assert_eq!(searches.take(), title_only);
    // Tab goes on to the year, whose Enter searches too.
    click(260., 228.);
    type_key(Key::Tab.into());
    type_text("1984");
    type_key(Key::Return.into());
    assert_eq!(searches.take(), vec![("West End".into(), "1984".into())]);
    // An ID, pasted with the keyboard and from the field's menu, is applied with Enter and
    // with the button.
    for keyboard in [true, false] {
        clipboard.replace("tt1234567".into());
        rematch.set_shown(true);
        draw();
        click(260., 270.);
        if keyboard {
            shortcut("v");
        } else {
            pointer(260., 270., PointerEventButton::Right);
            click(326., 429.);
        }
        assert_eq!(rematch.get_pasted_id().as_str(), "tt1234567");
        assert!(rematch.get_shown() && applied.borrow().is_empty());
        if keyboard {
            type_key(Key::Return.into());
        } else {
            click(715., 270.);
        }
        assert_eq!(applied.take().as_str(), "tt1234567");
        assert!(!rematch.get_shown());
        rematch.set_pasted_id("".into());
        draw();
    }
    // Enter in an empty field does nothing. Esc closes the dialog without applying anything.
    rematch.set_shown(true);
    draw();
    click(260., 270.);
    type_key(Key::Return.into());
    assert!(rematch.get_shown());
    type_text("tt7654321");
    type_key(Key::Escape.into());
    assert!(!rematch.get_shown());
    assert!(applied.borrow().is_empty() && searches.borrow().is_empty());
    assert_eq!(browse.get_query().as_str(), "West End");
    ui.hide().unwrap();
}

#[test]
fn fix_match_close_dismisses_only_the_foreground_match_with_pending_work() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let rematch = ui.global::<RematchData>();
    rematch.on_apply(|_, _| panic!("closing must not apply a match"));
    ui.show().unwrap();
    let draw = || {
        slint::platform::update_timers_and_animations();
        let size = ui.window().size();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
        });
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
        draw();
    };

    // A movie opened from a context menu returns to the library.
    window.set_size(slint::PhysicalSize::new(960, 720));
    rematch.invoke_open(
        "movie".into(),
        "Film.mkv".into(),
        rematch.invoke_hint(false),
    );
    draw();
    assert!(rematch.get_shown());
    click(720., 590.);
    assert!(!rematch.get_shown());
    assert_eq!(ui.get_dialog_layer(), 0);

    // Start in an episode's information page and click its actual Fix Match
    // button. The first click on Close must return to that same page.
    window.set_size(slint::PhysicalSize::new(900, 470));
    let details = ui.global::<DetailsData>();
    details.set_state(DetailsState {
        visible: true,
        is_episode: true,
        record_key: "episode".into(),
        raw_filename: "Show.S02E07.mkv".into(),
        ..Default::default()
    });
    draw();
    click(120., 325.);
    assert!(rematch.get_shown());
    let session = rematch.get_session();
    rematch.set_status("Searching TMDB…".into());
    set_status(&ui, "A background update finished.");
    draw();
    assert!(ui.get_show_status() && ui.get_status_deferred());
    click(690., 412.);
    assert!(!rematch.get_shown());
    assert_ne!(rematch.get_session(), session);
    assert!(details.get_state().visible);
    assert_eq!(ui.get_dialog_layer(), 2);
    assert!(ui.get_show_status() && !ui.get_status_deferred());
    assert_eq!(ui.get_status_text(), "A background update finished.");
    set_status(&ui, "");
    details.set_state(DetailsState::default());
    draw();

    // The result list and a long diagnostic must leave Close in place.
    // A completed Find Unmatched review waits for this dialog to close.
    window.set_size(slint::PhysicalSize::new(1080, 550));
    rematch.invoke_open_show("show".into(), "Example".into());
    rematch.set_candidates(ModelRc::new(VecModel::from(vec![
        RematchCandidateItem {
            label: "One possible match".into(),
            imdb_id: "tt1234567".into(),
        };
        30
    ])));
    rematch.set_input_error(
        "The provider could not complete this request. "
            .repeat(40)
            .into(),
    );
    let review = ui.global::<ReviewData>();
    review.set_shown(true);
    draw();
    click(780., 492.);
    assert!(!rematch.get_shown());
    assert!(review.get_shown());
    assert_eq!(rematch.get_candidates().row_count(), 0);
    ui.hide().unwrap();
}

#[test]
fn settings_opens_directly_and_shares_one_edit_session_across_three_tabs() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let settings = ui.global::<SettingsData>();
    settings.set_auto_scan(false);
    settings.set_api_key("saved".into());
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(960, 720));
    let render = || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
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
        render();
    };
    // Crossing the direct command while browsing the Library menu is not a click.
    render();
    click(32., 18.);
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(97., 18.),
    });
    render();
    assert!(!settings.get_shown());
    assert_eq!(settings.get_session(), 0);
    press(Key::Escape);

    // A single click on Settings must open the applet without a popup.
    // Reopening starts a fresh edit session, even after cancelling on another tab.
    for session in 1..=2 {
        render();
        click(97., 18.);
        assert!(settings.get_shown());
        assert_eq!(settings.get_tab(), 0);
        assert_eq!(settings.get_session(), session);
        assert_eq!(settings.get_pending_api_key().as_str(), "saved");
        assert!(!settings.get_pending_auto_scan());
        settings.set_pending_api_key("discard".into());
        // Click Scanning, View and Keys inside the same applet.
        for (x, tab) in [(372., 1), (474., 2), (270., 0), (372., 1)] {
            click(x, 219.);
            assert_eq!(settings.get_tab(), tab);
            assert_eq!(settings.get_session(), session);
            assert_eq!(settings.get_pending_api_key().as_str(), "discard");
            if tab == 1 {
                settings.set_pending_auto_scan(true);
            }
            assert!(settings.get_pending_auto_scan());
        }
        // A repeated command cannot reset the user's in-progress settings.
        click(97., 18.);
        assert_eq!(settings.get_session(), session);
        assert_eq!(settings.get_tab(), 1);
        assert_eq!(settings.get_pending_api_key().as_str(), "discard");
        // Esc does what Cancel does.
        if session == 1 {
            press(Key::Escape);
        } else {
            click(640., 572.);
        }
        assert!(!settings.get_shown());
        assert_eq!(settings.get_api_key().as_str(), "saved");
        assert!(!settings.get_auto_scan());
    }
    ui.hide().unwrap();
}
