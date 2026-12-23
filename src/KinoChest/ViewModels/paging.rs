//! Splits plots into pages and cover titles into lines, measured with the font and scaling in use.
use super::{MainWindow, PageLayout, PlotLayout};
use crate::Controls::paging::{cover_lines, split};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

pub(super) fn register(ui: &MainWindow) {
    let layout = ui.global::<PageLayout>();
    let weak = ui.as_weak();
    layout.on_cover_lines(move |title, width, capacity| {
        let Some(ui) = weak.upgrade() else {
            return ModelRc::default();
        };
        if width <= 0. || capacity <= 0 {
            return ModelRc::default();
        }
        let rows = cover_lines(&title, capacity as usize, |line| {
            ui.invoke_measure_cover_line(line.into()) <= width
        });
        ModelRc::new(VecModel::from(rows))
    });
    let weak = ui.as_weak();
    layout.on_split(move |text, width, height, anchor| {
        let Some(ui) = weak.upgrade() else {
            return PlotLayout::default();
        };
        split_plot(&ui, &text, width, height, anchor)
    });
}

/// Splits a plot into pages of this size, open at the one that holds `anchor`, an offset into the plot.
fn split_plot(ui: &MainWindow, text: &str, width: f32, height: f32, anchor: i32) -> PlotLayout {
    let parts = split(text, |part| {
        ui.invoke_measure_text(part.into(), width) <= height
    });
    // Each slice still refers to the original plot. Its byte offset
    // remains stable even when wrapping trims whitespace between pages.
    let starts = parts
        .iter()
        .map(|part| {
            let offset = part.as_ptr() as usize - text.as_ptr() as usize;
            i32::try_from(offset).unwrap_or(i32::MAX)
        })
        .collect::<Vec<_>>();
    let current = starts
        .partition_point(|start| *start <= anchor)
        .saturating_sub(1);
    let pages = parts
        .into_iter()
        .map(SharedString::from)
        .collect::<Vec<_>>();
    PlotLayout {
        pages: ModelRc::new(VecModel::from(pages)),
        starts: ModelRc::new(VecModel::from(starts)),
        current: current as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MainWindow::bindings::DetailsData;

    #[test]
    fn poster_title_uses_the_active_font_and_remeasures_changed_text() {
        use slint::Model;
        let window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(900, 470));
        let width = |s: &str| ui.invoke_measure_cover_line(s.into());
        let layout = ui.global::<PageLayout>();
        let read = |s: &str, available, limit| {
            layout
                .invoke_cover_lines(s.into(), available, limit)
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
        };
        let title = "Northern Sky (2023)";
        let word = width("Northern");
        let pair = width("Northern Sky");
        let full = width(title);
        assert!(word > 0. && pair > word && full > pair);
        assert!(width("WWW") > width("iii"));
        assert!(read(title, 0., 4).is_empty());
        assert_eq!(read(title, word - 1., 5).first().unwrap(), "Northern");
        assert_eq!(read(title, pair, 4), ["Northern Sky", "(2023)"]);
        assert_eq!(read(title, full, 4), [title]);
        assert_eq!(read("Pine Lake", width("Pine Lake"), 4), ["Pine Lake"]);
        assert_eq!(read(title, pair, 1), ["Northern Sky…"]);
        assert_eq!(read(title, full, 4), [title]);
        ui.hide().unwrap();
    }

    #[test]
    fn paging_and_resizing_a_plot_keep_all_file_fields_visible() {
        use crate::MainWindow::{
            bindings::{DetailsState, TechnicalInfo, TechnicalRow},
            offscreen::offscreen_window,
        };
        use slint::platform::{PointerEventButton, WindowEvent};

        let window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        ui.show().unwrap();
        let small = slint::PhysicalSize::new(900, 470);
        let wide = slint::PhysicalSize::new(1190, 828);
        let click = |x, y| {
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            ui.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            ui.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        let render = || {
            let size = ui.window().size();
            let width = size.width as usize;
            let mut pixels = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|r| {
                    r.render(&mut pixels, width);
                });
            }
            pixels
        };
        let fields = |value: &str| TechnicalInfo {
            rows: ModelRc::new(VecModel::from(
                (1..=10)
                    .map(|n| TechnicalRow {
                        label: format!("Field {n}").into(),
                        value: format!("{value} {n}").into(),
                    })
                    .collect::<Vec<_>>(),
            )),
            ..Default::default()
        };
        let details = ui.global::<DetailsData>();
        for episode in [false, true] {
            window.set_size(small);
            details.set_state(DetailsState {
                visible: true,
                record_key: if episode {
                    "series/pilot.mkv"
                } else {
                    "movie.mkv"
                }
                .into(),
                headline: "The Crossing".into(),
                is_episode: episode,
                manual_match: episode,
                show_line: if episode {
                    "Crossings (S01E01, 2019)"
                } else {
                    ""
                }
                .into(),
                plot: (1..=100)
                    .map(|n| format!("The train reaches station {n}. "))
                    .collect::<String>()
                    .into(),
                ..Default::default()
            });
            // The reader is already open when the background check returns.
            details.set_technical(crate::ViewModels::technical::message(
                "Reading file information…",
            ));
            let _ = render();
            let check_fields = |size: slint::PhysicalSize, top, step, columns: [usize; 2]| {
                window.set_size(size);
                let details_page = ui.global::<DetailsData>();
                details_page.set_technical(fields("AAAA"));
                let first = render();
                details_page.set_technical(fields("BBBB"));
                let second = render();
                // Vary just the data. Each of the five values in both columns
                // must draw distinct pixels, even at the minimum window size.
                for x in columns {
                    for i in 0..5 {
                        let y = top + i * step;
                        assert!(
                            (y..y + step).any(|line| {
                                let start = line * size.width as usize + x;
                                first[start..start + 105] != second[start..start + 105]
                            }),
                            "missing field at {x}, {y}, episode={episode}"
                        );
                    }
                }
                second
            };
            let wide_first = check_fields(wide, 574usize, 27usize, [459, 827]);
            let first = check_fields(small, 326, 20, [384, 682]);
            let pane = |pixels: &[slint::Rgb8Pixel]| {
                (181..234)
                    .flat_map(|y| pixels[y * 900 + 285..y * 900 + 842].iter().copied())
                    .collect::<Vec<_>>()
            };
            let card = |pixels: &[slint::Rgb8Pixel]| {
                (290..434)
                    .flat_map(|y| pixels[y * 900 + 264..y * 900 + 864].iter().copied())
                    .collect::<Vec<_>>()
            };
            click(802., 260.);
            let next = render();
            assert!(pane(&first) != pane(&next), "Next must turn the plot page");
            assert!(card(&first) == card(&next), "Next changed the file details");
            window.set_size(wide);
            let enlarged = render();
            for y in 538..718 {
                let strip = y * 1190 + 339..y * 1190 + 1079;
                assert!(
                    wide_first[strip.clone()] == enlarged[strip],
                    "file details changed after enlargement"
                );
            }
            window.set_size(small);
            let restored = render();
            assert!(pane(&next) == pane(&restored), "lost the selected passage");
            assert!(
                card(&next) == card(&restored),
                "lost file details on restore"
            );
            click(702., 260.);
            let back = render();
            assert!(
                pane(&first) == pane(&back),
                "Previous must restore the first passage"
            );
            assert!(
                card(&first) == card(&back),
                "Previous changed the file details"
            );
            details.set_state(DetailsState::default());
            let _ = render();
        }
        ui.hide().unwrap();
    }

    #[test]
    fn resizing_a_plot_keeps_the_passage_chosen_with_next() {
        use crate::MainWindow::{bindings::DetailsState, offscreen::offscreen_window};
        use slint::platform::{PointerEventButton, WindowEvent};

        let window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        register(&ui);
        ui.show().unwrap();
        let large = slint::PhysicalSize::new(1190, 828);
        let small = slint::PhysicalSize::new(900, 470);
        window.set_size(large);
        ui.global::<DetailsData>().set_state(DetailsState {
            visible: true,
            record_key: "Winter Express.mkv".into(),
            headline: "Winter Express".into(),
            plot: (1..=150)
                .map(|n| format!("The train reaches station {n}. "))
                .collect::<String>()
                .into(),
            ..Default::default()
        });
        // Compare only the text, away from the page controls and their hover state.
        let passage = || {
            let size = ui.window().size();
            let width = size.width as usize;
            let mut pixels = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, width);
                });
            }
            (245..315)
                .flat_map(|y| pixels[y * width + 390..y * width + 810].iter().copied())
                .collect::<Vec<_>>()
        };
        let wide_first = passage();
        window.set_size(small);
        let narrow_first = passage();
        let position = slint::LogicalPosition::new(802., 404.);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        let narrow_second = passage();
        assert!(narrow_second != narrow_first, "Next must turn the page");

        // The start of narrow page two fits on the first wide page. Restoring
        // the original size should return to page two, even after several reflows.
        for _ in 0..2 {
            window.set_size(large);
            assert!(
                passage() == wide_first,
                "enlarging the plot skipped unread text"
            );
            window.set_size(small);
            assert!(
                passage() == narrow_second,
                "shrinking the plot lost the reading position"
            );
        }
        ui.hide().unwrap();
    }
}
