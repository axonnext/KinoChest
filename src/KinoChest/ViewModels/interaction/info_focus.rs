//! Double-click real covers and verify that an information page opens without a highlighted
//! control, keeps what is typed to itself, and works with the keyboard.
//! The dimmed margin focuses the modal scope, giving us a reference frame
//! independent of the platform's focus colour or the selected theme.
use super::*;
use crate::MainWindow::bindings::{
    BrowseData, CoversData, DeleteQuestion, DeletionData, DetailsData, LibraryData, SeriesData,
    ShelfCover, ShelfRow, Theme,
};
use slint::ComponentHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};

#[test]
fn opening_information_keeps_controls_neutral_until_tab_is_pressed() {
    const W: usize = 960;
    const H: usize = 720;
    let window = offscreen_window();
    let ui = MainWindow::new().unwrap();
    let browse = ui.global::<BrowseData>();
    browse.set_shelf_view(true);
    ui.global::<LibraryData>().set_opened(true);
    browse.set_total(2);
    let covers_page = ui.global::<CoversData>();
    covers_page.set_lines(ModelRc::new(VecModel::from(vec![ShelfRow {
        kind: 2,
        covers: ModelRc::new(VecModel::from(vec![
            ShelfCover {
                key: "film".into(),
                title: "Winter Express".into(),
                ..Default::default()
            },
            ShelfCover {
                key: "tv".into(),
                title: "Crossings".into(),
                is_series: true,
                ..Default::default()
            },
        ])),
        ..Default::default()
    }])));
    let weak = ui.as_weak();
    covers_page.on_opened(move |key| {
        let ui = weak.upgrade().unwrap();
        let options = ModelRc::new(VecModel::from(vec![
            SharedString::from("Adventure"),
            "Drama".into(),
        ]));
        if key == "tv" {
            ui.global::<SeriesData>().set_state(SeriesPanelState {
                visible: true,
                cover_key: key,
                title: "Crossings".into(),
                shelf_options: options,
                ..Default::default()
            });
        } else {
            ui.global::<DetailsData>().set_state(DetailsState {
                visible: true,
                record_key: key,
                headline: "Winter Express".into(),
                shelf_options: options,
                ..Default::default()
            });
        }
    });
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(W as u32, H as u32));
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let render = || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut pixels = vec![slint::Rgb8Pixel::default(); W * H];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, W);
        });
        pixels
    };
    let settle = || {
        render();
        std::thread::sleep(std::time::Duration::from_millis(230));
        render()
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
    let press = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    };
    let check = |kind: &str| {
        let margin = slint::LogicalPosition::new(5., 300.);
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position: margin });
        let opening = settle();
        // Check ordinary text everywhere. Return and Space have separate
        // actions on a drop-down and the default button of a confirmation.
        press("x".into());
        if matches!(kind, "delete" | "genre") {
            ui.window()
                .dispatch_event(WindowEvent::WindowActiveChanged(false));
            ui.window()
                .dispatch_event(WindowEvent::WindowActiveChanged(true));
        } else {
            press(Key::Return.into());
            press(Key::Space.into());
        }
        assert!(ui.global::<BrowseData>().get_query().is_empty());
        assert!(match kind {
            "series" => ui.global::<SeriesData>().get_state().visible,
            "delete" => ui.global::<DeletionData>().get_question().visible,
            _ => ui.global::<DetailsData>().get_state().visible,
        });
        let after_typing = settle();
        press(Key::Tab.into());
        let after_tab = settle();
        click(margin.x, margin.y);
        let neutral = settle();
        // Compare the opaque interior, excluding background hover animation.
        let (x_pad, top, bottom) = if kind == "delete" {
            (246, 206, 554)
        } else {
            (26, 66, H - 66)
        };
        let changed = |other: &[slint::Rgb8Pixel]| {
            (top..bottom)
                .map(|y| {
                    let span = y * W + x_pad..(y + 1) * W - x_pad;
                    neutral[span.clone()]
                        .iter()
                        .zip(&other[span])
                        .filter(|(a, b)| a != b)
                        .count()
                })
                .sum::<usize>()
        };
        assert_eq!(
            changed(&opening),
            0,
            "{kind} highlighted a control on opening"
        );
        assert_eq!(changed(&after_typing), 0, "{kind} responded to typing");
        assert_ne!(changed(&after_tab), 0, "{kind} shows no focus after Tab");
    };
    let details = ui.global::<DetailsData>();
    let series = ui.global::<SeriesData>();
    let chosen = Rc::new(std::cell::Cell::new(-1));
    let selected = Rc::clone(&chosen);
    details.on_shelf_chosen(move |_, index| selected.set(index));
    let delete = ui.global::<DeletionData>();
    let proceed = Rc::new(std::cell::Cell::new(false));
    let confirmed = Rc::clone(&proceed);
    delete.on_proceed(move || confirmed.set(true));
    let weak = ui.as_weak();
    delete.on_abort(move || {
        weak.upgrade()
            .unwrap()
            .global::<DeletionData>()
            .set_question(DeleteQuestion::default());
    });
    for dark in [true, false] {
        ui.global::<Theme>().invoke_apply(dark);
        render();
        for (key, x) in [("film", 265.), ("tv", 357.)] {
            render();
            click(x, 150.);
            assert_eq!(covers_page.get_selected().as_str(), key);
            click(x, 150.);
            render();
            if key == "film" {
                assert!(details.get_state().visible);
                check("movie");

                // Select the second genre, close the list, and compare the
                // selector with the same choice after clicking the margin.
                chosen.set(-1);
                click(130., 532.);
                render();
                click(130., 575.);
                render();
                assert_eq!(chosen.get(), 1, "genre selection failed");
                check("genre");

                // Abort remains the safe default before keyboard navigation.
                // These callbacks change only test state, with no file I/O.
                let ask = || {
                    delete.set_question(DeleteQuestion {
                        visible: true,
                        question: "Delete this movie?".into(),
                        title: "Winter Express".into(),
                        ..Default::default()
                    });
                    render();
                };
                ask();
                check("delete");
                let abort = place_of(&ui, "Abort").center();
                click(abort.x, abort.y);
                render();
                assert!(!delete.get_question().visible);
                for key in [Key::Return, Key::Space, Key::Escape] {
                    ask();
                    press(key.into());
                    render();
                    assert!(!delete.get_question().visible, "Abort should close Delete");
                }
                assert!(!proceed.get(), "Proceed must never be the default");
                check("movie");
                // Esc does what Close does.
                if dark {
                    press(Key::Escape.into());
                } else {
                    click(130., 646.);
                }
                render();
                assert!(!details.get_state().visible);
            } else {
                assert!(series.get_state().visible);
                check("series");
                details.set_state(DetailsState {
                    visible: true,
                    is_episode: true,
                    record_key: "episode".into(),
                    headline: "Departure".into(),
                    show_line: "Crossings S01E01".into(),
                    ..Default::default()
                });
                render();
                check("episode");
                click(130., 646.); // Close
                render();
                assert!(!details.get_state().visible);
                render();
                assert!(series.get_state().visible);
                check("series");
                press(Key::Escape.into());
                render();
                assert!(!series.get_state().visible);
                series.set_state(SeriesPanelState::default());
            }
            render();
        }
    }
    ui.hide().unwrap();
}
