//! The window and its dialogs worked with Tab, Enter, Space, Esc and the arrow keys.
use super::*;
use crate::MainWindow::bindings::{
    AboutData, CoversData, DeleteQuestion, DeletionData, ImdbData, MovieSuggestion, SavingData,
    ScanData, ShelfCover, ShelfRow,
};
use crate::MainWindow::watch_focus;
use slint::platform::{Key, PointerEventButton, WindowEvent};

const W: u32 = 960;
const H: u32 = 720;

struct Keyboard {
    ui: MainWindow,
    window: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl Keyboard {
    fn new() -> Self {
        let window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        ui.global::<LibraryData>().set_opened(true);
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(W, H));
        let keyboard = Self { ui, window };
        keyboard.draw();
        keyboard
    }

    fn draw(&self) {
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            self.window.draw_if_needed(|renderer| {
                let mut pixels = vec![slint::Rgb8Pixel::default(); (W * H) as usize];
                renderer.render(&mut pixels, W as usize);
            });
        }
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }

    fn click(&self, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.draw();
    }
}

/// Every dialog that can be open at once, from the back to the front.
#[test]
fn esc_closes_the_front_dialog_and_chooses_nothing() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    let log = Rc::new(RefCell::new(Vec::new()));
    let saving = ui.global::<SavingData>();
    let scan = ui.global::<ScanData>();
    let deletion = ui.global::<DeletionData>();
    let review = ui.global::<ReviewData>();
    let imdb = ui.global::<ImdbData>();
    saving.on_retry(|| panic!("saved again"));
    saving.on_leave(|| panic!("left with unsaved changes"));
    scan.on_accept_drive(|| panic!("accepted another drive"));
    scan.on_start(|| panic!("started a scan"));
    scan.on_cancel(|| panic!("stopped the scan"));
    deletion.on_proceed(|| panic!("deleted a video"));
    review.on_apply(|| panic!("applied the matches"));
    ui.global::<RematchData>()
        .on_apply(|_, _| panic!("applied a match"));
    ui.global::<SettingsData>()
        .on_save(|_, _, _, _, _, _, _, _| panic!("saved the settings"));
    macro_rules! answer {
        ($data:ident.$callback:ident, $name:literal, $ui:ident => $close:expr) => {{
            let log = log.clone();
            let weak = ui.as_weak();
            $data.$callback(move || {
                log.borrow_mut().push($name);
                let $ui = weak.upgrade().unwrap();
                $close
            });
        }};
    }
    answer!(saving.on_stay, "stay", ui => ui.global::<SavingData>().set_warning("".into()));
    answer!(scan.on_reject_drive, "another drive", ui => ui
        .global::<ScanData>()
        .set_drive_question("".into()));
    answer!(scan.on_close, "scan", ui => ui.global::<ScanData>().set_shown(false));
    answer!(deletion.on_abort, "abort", ui => ui
        .global::<DeletionData>()
        .set_question(DeleteQuestion::default()));
    answer!(review.on_dismiss, "review", ui => ui.global::<ReviewData>().set_shown(false));
    answer!(imdb.on_cancel, "check", ui => ui.global::<ReviewData>().set_checking(false));

    let shown = SeriesPanelState {
        visible: true,
        ..Default::default()
    };
    ui.global::<SeriesData>().set_state(shown);
    ui.global::<DetailsData>().set_state(DetailsState {
        visible: true,
        ..Default::default()
    });
    scan.set_shown(true);
    scan.set_stage(2);
    ui.global::<SettingsData>().set_shown(true);
    review.set_shown(true);
    ui.global::<RematchData>().set_shown(true);
    deletion.set_question(DeleteQuestion {
        visible: true,
        ..Default::default()
    });
    ui.global::<AboutData>().set_shown(true);
    scan.set_drive_question("Is this the same drive?".into());
    saving.set_warning("A change could not be saved.".into());
    keyboard.draw();
    for (layer, answers) in [
        (9, 1),
        (8, 2),
        (7, 2),
        (6, 3),
        // Fix Match, and the review that waits behind it.
        (5, 3),
        (5, 4),
        (4, 4),
        (3, 5),
        (2, 5),
        (1, 5),
    ] {
        assert_eq!(ui.get_dialog_layer(), layer);
        keyboard.press(Key::Escape);
        assert_eq!(log.borrow().len(), answers, "layer {layer}");
    }
    assert_eq!(ui.get_dialog_layer(), 0);
    keyboard.press(Key::Escape);
    review.set_checking(true);
    keyboard.draw();
    keyboard.press(Key::Escape);
    assert_eq!(ui.get_dialog_layer(), 0);
    assert_eq!(
        *log.borrow(),
        ["stay", "another drive", "abort", "review", "scan", "check"]
    );
    ui.hide().unwrap();
}

#[test]
fn enter_opens_what_tab_has_reached_on_the_shelf() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    let browse = ui.global::<BrowseData>();
    browse.set_shelf_view(true);
    browse.set_total(2);
    let covers = ui.global::<CoversData>();
    let cover = |key: &str| ShelfCover {
        key: key.into(),
        title: key.into(),
        ..Default::default()
    };
    covers.set_lines(ModelRc::new(VecModel::from(vec![
        ShelfRow {
            title: "Movies".into(),
            expanded: true,
            ..Default::default()
        },
        ShelfRow {
            kind: 2,
            covers: ModelRc::new(VecModel::from(vec![cover("first"), cover("second")])),
            ..Default::default()
        },
    ])));
    let log = Rc::new(RefCell::new(Vec::new()));
    let called = log.clone();
    covers.on_section_toggled(move |title| called.borrow_mut().push(title.to_string()));
    let called = log.clone();
    covers.on_opened(move |key| called.borrow_mut().push(key.to_string()));
    keyboard.draw();
    keyboard.click(240., 135.);
    assert_eq!(log.take(), ["Movies"]);
    keyboard.press(Key::Return);
    keyboard.press(Key::Space);
    assert_eq!(log.take(), ["Movies", "Movies"]);
    for key in ["first", "second"] {
        keyboard.press(Key::Tab);
        assert!(log.borrow().is_empty());
        keyboard.press(Key::Return);
        assert_eq!(log.take(), [key]);
        assert_eq!(covers.get_selected().as_str(), key);
    }
    keyboard.press(Key::Backtab);
    keyboard.press(Key::Space);
    assert_eq!(log.take(), ["first"]);
    ui.hide().unwrap();
}

#[test]
fn matches_are_ticked_with_space_and_enter() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    let review = ui.global::<ReviewData>();
    let rows = (0..3)
        .map(|n| MovieSuggestion {
            source_index: 10 + n,
            title: format!("Title {n}").into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    review.set_rows(ModelRc::new(VecModel::from(rows)));
    let ticked = Rc::new(RefCell::new(Vec::new()));
    let log = ticked.clone();
    review.on_toggle(move |index| log.borrow_mut().push(index));
    review.on_open_title(|_| {});
    review.set_shown(true);
    keyboard.draw();
    // The search, the four filters, and the first match.
    for _ in 0..5 {
        keyboard.press(Key::Tab);
    }
    keyboard.press(Key::Space);
    keyboard.press(Key::Return);
    assert_eq!(ticked.take(), [10, 10]);
    // Its link, and the next match.
    keyboard.press(Key::Tab);
    keyboard.press(Key::Space);
    assert!(ticked.borrow().is_empty());
    keyboard.press(Key::Tab);
    keyboard.press(Key::Space);
    assert_eq!(ticked.take(), [11]);
    ui.hide().unwrap();
}

#[test]
fn settings_are_changed_and_saved_without_the_mouse() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    let settings = ui.global::<SettingsData>();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = saved.clone();
    settings.on_save(move |omdb, tvdb, _, _, _, _, _, _| {
        log.borrow_mut().push((omdb.to_string(), tvdb.to_string()));
    });
    settings.invoke_open();
    keyboard.draw();
    for (key, tab) in [
        (Key::RightArrow, 1),
        (Key::RightArrow, 2),
        (Key::RightArrow, 2),
        (Key::LeftArrow, 1),
        (Key::LeftArrow, 0),
        (Key::LeftArrow, 0),
    ] {
        keyboard.press(key);
        assert_eq!(settings.get_tab(), tab);
    }
    keyboard.press(Key::Tab);
    for letter in "omdb".chars() {
        keyboard.press(letter);
    }
    keyboard.press(Key::Tab);
    for letter in "tvdb".chars() {
        keyboard.press(letter);
    }
    assert!(settings.get_shown() && saved.borrow().is_empty());
    keyboard.press(Key::Return);
    assert!(!settings.get_shown());
    assert_eq!(saved.take(), [("omdb".into(), "tvdb".into())]);
    assert_eq!(settings.get_api_key().as_str(), "omdb");
    ui.hide().unwrap();
}

#[test]
fn tab_stays_in_the_front_dialog() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    let rematch = ui.global::<RematchData>();
    rematch.on_search(|_, _| {});
    rematch.set_shown(true);
    keyboard.draw();
    // Three fields, the buttons beside them and Close, four times over. Tab selects the text of
    // a field, so what is typed replaces it.
    for _ in 0..4 * 6 {
        keyboard.press("x");
        keyboard.press(Key::Tab);
    }
    keyboard.press("y");
    assert_eq!(rematch.get_query().as_str(), "y");
    assert_eq!(rematch.get_year().as_str(), "x");
    assert_eq!(rematch.get_pasted_id().as_str(), "x");
    assert!(ui.global::<BrowseData>().get_query().is_empty());
    assert!(rematch.get_shown());
    ui.hide().unwrap();
}

#[test]
fn a_dialog_keeps_the_keys_when_its_focused_button_goes_away() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    watch_focus(ui);
    let scan = ui.global::<ScanData>();
    let log = Rc::new(RefCell::new(Vec::new()));
    let weak = ui.as_weak();
    let called = log.clone();
    scan.on_start(move || {
        called.borrow_mut().push("scan");
        weak.upgrade().unwrap().global::<ScanData>().set_stage(2);
    });
    let called = log.clone();
    scan.on_close(move || called.borrow_mut().push("hide"));
    scan.set_stage(1);
    scan.set_shown(true);
    keyboard.draw();
    keyboard.press(Key::Tab);
    keyboard.press(Key::Return);
    assert_eq!(log.take(), ["scan"]);
    std::thread::sleep(std::time::Duration::from_millis(120));
    keyboard.draw();
    // Nothing is chosen yet, and Tab begins with the first button.
    keyboard.press(Key::Return);
    assert!(log.borrow().is_empty());
    keyboard.press(Key::Escape);
    assert_eq!(log.take(), ["hide"]);
    keyboard.press(Key::Tab);
    keyboard.press(Key::Return);
    assert_eq!(log.take(), ["hide"]);
    ui.hide().unwrap();
}

#[test]
fn a_list_box_chooses_with_enter_and_forgets_with_esc() {
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    let browse = ui.global::<BrowseData>();
    let sorted = Rc::new(RefCell::new(Vec::new()));
    let log = sorted.clone();
    let weak = ui.as_weak();
    browse.on_updated(move || {
        let ui = weak.upgrade().unwrap();
        log.borrow_mut().push(ui.global::<BrowseData>().get_sort());
    });
    // The search field, Shelf, List, and the sort order.
    keyboard.click(321., 75.);
    for _ in 0..3 {
        keyboard.press(Key::Tab);
    }
    sorted.take();
    // The arrow keys change the choice while the list is closed, and stop at its ends.
    for key in [Key::DownArrow, Key::UpArrow, Key::UpArrow, Key::DownArrow] {
        keyboard.press(key);
    }
    assert_eq!(sorted.take(), [1, 0, 1]);
    for (choose, order) in [(Key::Escape, 1), (Key::Return, 4)] {
        keyboard.press(Key::Return);
        for _ in 0..9 {
            keyboard.press(Key::DownArrow);
        }
        assert!(sorted.borrow().is_empty());
        keyboard.press(choose);
        assert_eq!(browse.get_sort(), order);
    }
    assert_eq!(sorted.take(), [4]);
    // The box has the keys again.
    keyboard.press(Key::UpArrow);
    assert_eq!(sorted.take(), [3]);
    ui.hide().unwrap();
}

#[test]
fn the_name_over_a_cover_goes_away_when_its_page_opens() {
    use slint::private_unstable_api::re_exports::WindowInner;
    let keyboard = Keyboard::new();
    let ui = &keyboard.ui;
    ui.global::<BrowseData>().set_total(1);
    let covers = ui.global::<CoversData>();
    covers.set_lines(ModelRc::new(VecModel::from(vec![ShelfRow {
        kind: 2,
        covers: ModelRc::new(VecModel::from(vec![ShelfCover {
            key: "film".into(),
            title: "Winter Express".into(),
            tooltip: "Winter Express (2018)".into(),
            ..Default::default()
        }])),
        ..Default::default()
    }])));
    let weak = ui.as_weak();
    covers.on_opened(move |key| {
        let details = weak.upgrade().unwrap();
        details.global::<DetailsData>().set_state(DetailsState {
            visible: true,
            record_key: key,
            ..Default::default()
        });
    });
    keyboard.draw();
    let names = || WindowInner::from_pub(ui.window()).active_popups().len();
    let rest = || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        keyboard.draw();
    };
    keyboard.click(265., 150.);
    rest();
    assert_eq!(names(), 1);
    keyboard.press(Key::Return);
    assert!(ui.global::<DetailsData>().get_state().visible);
    rest();
    assert_eq!(names(), 0);
    ui.hide().unwrap();
}
