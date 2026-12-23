//! The technical details of the video on the info page and of the episode highlighted on a show's
//! page. The series page reads only the file for the highlighted episode.
use super::{
    AppState, CatalogRow, DetailsData, MainWindow, SeriesData, TechnicalInfo, TechnicalRow, app,
    in_background, selection::SelectedVideo,
};
use crate::Core::{
    background::Kind::Interactive,
    merge::MergeSummary,
    models::{FileFingerprint, format_file_size},
    technical::{Report, file_report},
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{path::PathBuf, sync::Arc};

// Movie Info reads down the left column and then down the right.
// Keep unreported values out of the underlying file report and series rows.
const MOVIE_FIELDS: [&str; 10] = [
    "Duration",
    "Container",
    "Resolution",
    "Video Codec",
    "Colour Depth",
    "Dynamic Range",
    "Audio Codec",
    "Audio Channels",
    "Video Bitrate",
    "Overall Bitrate",
];

impl Report {
    /// The rows of the info page. A movie shows every field, with a dash for those not reported.
    fn into_details(mut self, is_episode: bool) -> TechnicalInfo {
        if !is_episode {
            let mut measured = self
                .rows
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>();
            self.rows = MOVIE_FIELDS
                .into_iter()
                .map(|label| {
                    let value = measured.remove(label).unwrap_or_else(|| "—".into());
                    (label, value)
                })
                .collect();
        }
        self.into()
    }
}

impl From<Report> for TechnicalInfo {
    fn from(report: Report) -> Self {
        let rows = report
            .rows
            .into_iter()
            .map(|(label, value)| TechnicalRow {
                label: label.into(),
                value: value.into(),
            })
            .collect::<Vec<_>>();
        Self {
            note: report.note.into(),
            file_size: report
                .measured_size
                .map(|size| format_file_size(u128::from(size)).into())
                .unwrap_or_default(),
            rows: ModelRc::new(VecModel::from(rows)),
        }
    }
}

pub(super) fn details_message(note: &str, is_episode: bool) -> TechnicalInfo {
    Report {
        note: note.into(),
        ..Default::default()
    }
    .into_details(is_episode)
}

pub(super) fn message(note: &str) -> TechnicalInfo {
    TechnicalInfo {
        note: note.into(),
        ..Default::default()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Selection {
    generation: u64,
    folder: PathBuf,
    root_id: String,
    cover: String,
    key: String,
    label: String,
    expected: FileFingerprint,
}

// The season model is sorted by episode, then file key. Checking just
// the neighbours also handles more than two copies of a single episode.
fn selected_label(
    rows: &impl Model<Data = CatalogRow>,
    index: usize,
    row: &CatalogRow,
    filename: &str,
) -> String {
    let multiple = [index.checked_sub(1), Some(index + 1)]
        .into_iter()
        .flatten()
        .filter(|&i| i < rows.row_count())
        .any(|i| {
            rows.row_data(i)
                .is_some_and(|other| other.episode_position == row.episode_position)
        });
    crate::Core::shelf::episode_file_caption(
        &row.episode_position,
        &row.episode_label,
        &row.record_key,
        multiple,
        filename,
    )
}

impl Selection {
    fn capture(ui: &MainWindow, st: &AppState) -> Option<Self> {
        let series = ui.global::<SeriesData>();
        let key = series.get_selected_file();
        if key.is_empty() {
            return None;
        }
        let panel = series.get_state();
        if !panel.visible {
            return None;
        }
        // The index contains only the current season. A slot may be reused
        // after navigation, so always resolve it by the catalogue key.
        let index = *st.series.index.borrow().get(key.as_str())?;
        let row = st.series.rows.row_data(index)?;
        let record = st.catalog.entries.get(key.as_str())?;
        if row.record_key != key || record.episode_numbers().is_none() {
            return None;
        }
        let label = selected_label(st.series.rows.as_ref(), index, &row, record.raw_filename());
        Some(Self {
            generation: st.catalog_generation,
            folder: st.catalog_folder.clone()?,
            root_id: st.catalog.root_identity.clone(),
            cover: panel.cover_key.to_string(),
            key: key.to_string(),
            label,
            expected: *record.fingerprint(),
        })
    }
}

// A new selection owns a new request even when the user returns to a
// previously selected file before its first read finishes.
pub(super) struct SeriesRequest(Arc<Selection>);

impl SeriesRequest {
    fn accepts(&self, result: &Arc<Selection>, selected: Option<&Selection>) -> bool {
        Arc::ptr_eq(&self.0, result) && selected == Some(result.as_ref())
    }
}

pub(super) fn clear_series(ui: &MainWindow, st: &mut AppState) {
    reset_selection(ui, &mut st.series.request, None);
}

// A scan can find the original file again after a temporary read failure.
// Retire the old request even if the key and fingerprint are identical.
// The season rebuild will read the retained selection again.
fn reset_selection(ui: &MainWindow, request: &mut Option<SeriesRequest>, key: Option<&str>) {
    *request = None;
    let series = ui.global::<SeriesData>();
    series.set_selected_file(key.unwrap_or_default().into());
    series.set_technical(Default::default());
}

/// The player may discover a missing episode before the next scan.
/// Keep the selected row, but reject a read queued before the failure.
pub(super) fn mark_series_file_missing(
    ui: &MainWindow,
    request: &mut Option<SeriesRequest>,
    key: &str,
) {
    let series = ui.global::<SeriesData>();
    if !series.get_state().visible || series.get_selected_file().as_str() != key {
        return;
    }
    let label = request
        .take()
        .filter(|r| r.0.key == key)
        .map(|r| r.0.label.clone())
        .unwrap_or_else(|| crate::Core::scanner::shown_key(key));
    show_missing_episode(ui, &label);
}

fn show_missing_episode(ui: &MainWindow, label: &str) {
    ui.global::<SeriesData>().set_technical(message(&format!(
        "{label}  ·  File not found. Rescan the library."
    )));
}

fn show_episode_report(ui: &MainWindow, label: &str, mut report: Report) {
    report.note = if report.note.is_empty() {
        label.to_owned()
    } else {
        format!("{label}  ·  {}", report.note)
    };
    ui.global::<SeriesData>()
        .set_technical(report.with_size().into());
}

/// A fresh Info read can discover that the selected file disappeared or
/// came back. Reuse only that new read, including an unavailable result.
pub(super) fn show_checked_file(
    ui: &MainWindow,
    st: &mut AppState,
    key: &str,
    report: Option<Report>,
) {
    let selected = Selection::capture(ui, st);
    apply_details_check(ui, &mut st.series.request, selected, key, report);
}

fn apply_details_check(
    ui: &MainWindow,
    request: &mut Option<SeriesRequest>,
    selected: Option<Selection>,
    key: &str,
    report: Option<Report>,
) {
    let details_page = ui.global::<DetailsData>();
    let mut details = details_page.get_state();
    if !details.visible || details.record_key.as_str() != key {
        return;
    }
    if let Some(selected) = selected.filter(|row| row.key == key) {
        // Give the finished read its own identity so an earlier background
        // read of this same selection cannot overwrite the newer result.
        *request = match &report {
            Some(fresh) => {
                show_episode_report(ui, &selected.label, fresh.clone());
                fresh
                    .measured_size
                    .map(|_| SeriesRequest(Arc::new(selected)))
            }
            None => {
                show_missing_episode(ui, &selected.label);
                None
            }
        };
    }
    let missing = report.is_none();
    details_page.set_technical(
        report
            .map(|file| file.into_details(details.is_episode))
            .unwrap_or_default(),
    );
    if details.file_missing != missing {
        details.file_missing = missing;
        details_page.set_state(details);
    }
}

/// The highlighted file can differ from the episode whose Info page is open.
/// Capture the current row even when its background read hasn't started yet.
pub(super) fn capture_series(ui: &MainWindow, st: &AppState) -> Option<SelectedVideo> {
    let series = ui.global::<SeriesData>();
    let key = series.get_selected_file();
    if !series.get_state().visible || !st.series.index.borrow().contains_key(key.as_str()) {
        return None;
    }
    SelectedVideo::capture_listed(&st.catalog, &st.missing_videos, &key)
}

/// Run after the scan resolves the panel's cover, before refresh rebuilds
/// the season. Retire the old read before its path can identify another file.
pub(super) fn restore_series(
    ui: &MainWindow,
    st: &mut AppState,
    selected: Option<SelectedVideo>,
    summary: &MergeSummary,
) {
    let key = selected.as_ref().and_then(|video| {
        video.episode_destination(
            &st.catalog,
            summary,
            &ui.global::<SeriesData>().get_state(),
            &st.series.tab,
        )
    });
    reset_selection(ui, &mut st.series.request, key);
}

fn start_series_read(
    request: &mut Option<SeriesRequest>,
    selection: Selection,
) -> Option<Arc<Selection>> {
    if request.as_ref().is_some_and(|r| *r.0 == selection) {
        return None;
    }
    let current = Arc::new(selection);
    *request = Some(SeriesRequest(current.clone()));
    Some(current)
}

fn finish_series_read(
    ui: &MainWindow,
    request: &mut Option<SeriesRequest>,
    current: &Arc<Selection>,
    selected: Option<&Selection>,
    report: Report,
) {
    if !request
        .as_ref()
        .is_some_and(|r| r.accepts(current, selected))
    {
        return;
    }
    // Only a failed read can be retried by clicking the same row. A
    // verified size is useful even for an unsupported container.
    if report.measured_size.is_none() {
        *request = None;
    }
    show_episode_report(ui, &current.label, report);
}

pub(super) fn sync_series(ui: &MainWindow, st: &mut AppState) {
    let Some(selection) = Selection::capture(ui, st) else {
        clear_series(ui, st);
        return;
    };
    let Some(current) = start_series_read(&mut st.series.request, selection) else {
        return;
    };
    ui.global::<SeriesData>()
        .set_technical(message(&format!("{}  ·  Reading file…", current.label)));
    if !in_background(ui, Interactive, move || {
        let report = file_report(
            &current.folder,
            &current.root_id,
            &current.key,
            current.expected,
        );
        move |ui: &MainWindow| {
            let state = app();
            let mut st = state.borrow_mut();
            let selected = Selection::capture(ui, &st);
            finish_series_read(
                ui,
                &mut st.series.request,
                &current,
                selected.as_ref(),
                report,
            );
        }
    }) {
        st.series.request = None;
        ui.global::<SeriesData>()
            .set_technical(message("Unable to start reading this episode file."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::technical::{Media, report, tests::sample};

    #[test]
    fn every_subset_of_movie_fields_keeps_the_same_two_columns() {
        let original = report(Some((
            Media {
                video_bps: 3_000_000,
                range: "PQ".into(),
                ..sample()
            },
            900_000_000,
        )));
        let labels = [
            "Duration",
            "Container",
            "Resolution",
            "Video Codec",
            "Colour Depth",
            "Dynamic Range",
            "Audio Codec",
            "Audio Channels",
            "Video Bitrate",
            "Overall Bitrate",
        ];
        assert_eq!(original.rows.len(), labels.len());
        for bits in 0..1usize << labels.len() {
            // The incoming measurements may be sparse and in any order.
            let mut input = original.clone();
            input.rows = original
                .rows
                .iter()
                .enumerate()
                .filter(|(n, _)| bits & (1 << n) != 0)
                .rev()
                .map(|(_, pair)| pair.clone())
                .collect();
            let grid = input.into_details(false);
            assert_eq!(grid.file_size, format_file_size(900_000_000));
            assert_eq!(grid.rows.row_count(), labels.len());
            for (n, label) in labels.iter().enumerate() {
                let field = grid.rows.row_data(n).unwrap();
                assert_eq!(field.label.as_str(), *label);
                let expected = if bits & (1 << n) != 0 {
                    original.rows[n].1.as_str()
                } else {
                    "—"
                };
                assert_eq!(field.value.as_str(), expected, "{label} with mask {bits}");
            }
        }
    }

    #[test]
    fn movie_placeholders_are_for_display_only() {
        let measured = report(Some((
            Media {
                container: "MP4".into(),
                ..Default::default()
            },
            0,
        )));
        let movie = measured.clone().into_details(false);
        assert_eq!(movie.rows.row_count(), 10);
        assert_eq!(movie.rows.row_data(1).unwrap().value, "MP4");
        assert_eq!(movie.rows.iter().filter(|row| row.value == "—").count(), 9);
        assert_eq!(movie.file_size, "0 B");
        let episode = measured.clone().into_details(true);
        assert_eq!(episode.rows.row_count(), 1);
        assert_eq!(episode.rows.row_data(0).unwrap().label, "Container");
        assert_eq!(measured.with_size().rows.len(), 2);
        assert_eq!(
            details_message("Reading file information…", true)
                .rows
                .row_count(),
            0
        );
        for (info, size) in [
            (details_message("Reading file information…", false), ""),
            (
                report(Some((Media::default(), 512))).into_details(false),
                "512 B",
            ),
            (report(None).into_details(false), ""),
        ] {
            assert!(!info.note.is_empty());
            assert_eq!(info.file_size.as_str(), size);
            assert_eq!(info.rows.row_count(), 10);
            assert!(info.rows.iter().all(|v| v.value == "—"));
        }
    }

    #[test]
    fn short_movie_plots_keep_each_value_in_its_column_at_both_window_sizes() {
        use crate::MainWindow::{
            bindings::{DetailsState, MainWindow},
            offscreen::offscreen_window,
        };
        use crate::ViewModels::paging;
        use slint::ComponentHandle;
        let window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        paging::register(&ui);
        ui.show().unwrap();
        let render = |value: &str, plot: &str| {
            let details = ui.global::<DetailsData>();
            details.set_state(DetailsState {
                visible: true,
                record_key: "Movie.mkv".into(),
                headline: "Night Crossing".into(),
                plot: plot.into(),
                ..Default::default()
            });
            details.set_technical(
                Report {
                    rows: MOVIE_FIELDS
                        .into_iter()
                        .map(|name| (name, value.to_owned()))
                        .collect(),
                    ..Default::default()
                }
                .into_details(false),
            );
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
            pixels
        };
        for (width, height, columns) in [
            (900usize, 470usize, [388usize, 682]),
            (1190, 828, [463, 827]),
        ] {
            window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
            let empty = render("AAAA", "");
            let one = render("AAAA", "A train reaches the last station.");
            let changed = render("BBBB", "A train reaches the last station.");
            for left in columns {
                // Count separate bands of changed pixels. Only the values
                // changed, so this also catches an invisible last row.
                let mut bands = 0;
                let mut last = None;
                for y in 0..height {
                    let span = y * width + left..y * width + left + 100;
                    if one[span.clone()] != changed[span.clone()] {
                        assert!(
                            empty[span.clone()] == one[span],
                            "a shorter plot moved a value"
                        );
                        if last.is_none_or(|prev| y > prev + 4) {
                            bands += 1;
                        }
                        last = Some(y);
                    }
                }
                assert_eq!(bands, 5, "window {width} column at {left}");
            }
        }
        ui.hide().unwrap();
    }

    #[test]
    fn selected_technical_label_distinguishes_each_copy_even_for_an_untitled_episode() {
        let rows = slint::VecModel::from(
            ["A/Finale.mkv", "B/Finale.mkv", "C/Finale.mkv", "Last.mkv"]
                .into_iter()
                .enumerate()
                .map(|(i, key)| CatalogRow {
                    episode_position: if i == 3 { "S02E06" } else { "S02E05" }.into(),
                    episode_label: if i == 0 { "North Shore" } else { "" }.into(),
                    record_key: key.into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        );
        for i in 0..3 {
            let row = rows.row_data(i).unwrap();
            let label = selected_label(&rows, i, &row, "Finale.mkv");
            assert!(label.ends_with(&crate::Core::scanner::shown_key(&row.record_key)));
            assert_eq!(label.matches("Finale.mkv").count(), 1);
            assert_eq!(label.contains("North Shore"), i == 0);
        }
        assert_eq!(
            selected_label(&rows, 3, &rows.row_data(3).unwrap(), "Last.mkv"),
            "S02E06 · Last.mkv"
        );
    }

    fn selection(key: &str) -> Selection {
        Selection {
            generation: 3,
            folder: "Shows".into(),
            root_id: "disk".into(),
            cover: "A".into(),
            key: key.into(),
            label: "Pilot".into(),
            expected: FileFingerprint::default(),
        }
    }

    fn episode(key: &str) -> Arc<Selection> {
        Arc::new(selection(key))
    }

    #[test]
    fn a_missing_launch_clears_measurements_only_for_the_selected_episode() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        let series = ui.global::<SeriesData>();
        series.set_state(crate::MainWindow::bindings::SeriesPanelState {
            visible: true,
            ..Default::default()
        });
        let selected = episode("one.mkv");
        let mut request = Some(SeriesRequest(selected.clone()));
        series.set_selected_file(selected.key.as_str().into());
        series.set_technical(
            Report {
                note: selected.label.clone(),
                rows: vec![("Container", "Matroska".into())],
                ..Default::default()
            }
            .into(),
        );
        mark_series_file_missing(&ui, &mut request, "two.mkv");
        assert_eq!(series.get_technical().rows.row_count(), 1);
        assert!(
            request
                .as_ref()
                .unwrap()
                .accepts(&selected, Some(&selected))
        );

        mark_series_file_missing(&ui, &mut request, "one.mkv");
        assert!(request.is_none());
        assert_eq!(series.get_selected_file(), "one.mkv");
        let info = series.get_technical();
        assert_eq!(info.rows.row_count(), 0);
        assert!(info.note.contains("Pilot"));
        assert!(info.note.contains("File not found"));
    }

    #[test]
    fn episode_info_refreshes_the_selected_file_when_it_disappears_and_returns() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        let key = "one.mkv";
        let series_page = ui.global::<SeriesData>();
        series_page.set_state(crate::MainWindow::bindings::SeriesPanelState {
            visible: true,
            ..Default::default()
        });
        series_page.set_selected_file(key.into());
        let details_page = ui.global::<DetailsData>();
        details_page.set_state(crate::MainWindow::bindings::DetailsState {
            visible: true,
            is_episode: true,
            record_key: key.into(),
            ..Default::default()
        });
        let old = episode(key);
        let mut request = Some(SeriesRequest(old.clone()));
        let measured = report(Some((
            Media {
                container: "Matroska".into(),
                ..Default::default()
            },
            1024,
        )));
        show_episode_report(&ui, &old.label, measured.clone());
        apply_details_check(&ui, &mut request, Some(selection(key)), key, None);
        assert!(request.is_none());
        assert!(details_page.get_state().file_missing);
        assert_eq!(series_page.get_selected_file(), key);
        let missing = series_page.get_technical();
        assert!(missing.note.contains("Pilot"));
        assert!(missing.note.contains("File not found"));
        assert_eq!(missing.rows.row_count(), 0);

        apply_details_check(&ui, &mut request, Some(selection(key)), key, Some(measured));
        assert!(!details_page.get_state().file_missing);
        let info = details_page.get_technical();
        let panel = series_page.get_technical();
        assert_eq!(info.rows.row_count(), 1);
        assert_eq!(info.file_size, "1 KB");
        assert_eq!(panel.rows.row_data(0).unwrap().value, info.file_size);
        assert_eq!(panel.rows.row_count(), 2);
        assert_eq!(panel.rows.row_data(0).unwrap().label, "File Size");
        assert_eq!(panel.rows.row_data(1).unwrap().value, "Matroska");
        assert_eq!(panel.note, "Pilot");
        assert!(!request.as_ref().unwrap().accepts(&old, Some(&old)));

        // A replacement can exist at the same path but fail verification.
        let unavailable = report(None);
        apply_details_check(
            &ui,
            &mut request,
            Some(selection(key)),
            key,
            Some(unavailable),
        );
        assert_eq!(details_page.get_technical().rows.row_count(), 0);
        assert!(details_page.get_technical().file_size.is_empty());
        assert_eq!(series_page.get_technical().rows.row_count(), 0);
        assert!(series_page.get_technical().note.contains("unavailable"));
        assert!(start_series_read(&mut request, selection(key)).is_some());
    }

    #[test]
    fn clicking_the_same_episode_retries_a_failed_read_once_without_replacing_a_valid_result() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        let key = "Meadow/Meadow.S02E01.mkv";
        let mut request = None;
        let first = start_series_read(&mut request, selection(key)).unwrap();
        assert!(start_series_read(&mut request, selection(key)).is_none());
        finish_series_read(&ui, &mut request, &first, Some(&first), report(None));
        let series_data = ui.global::<SeriesData>();
        assert!(series_data.get_technical().note.contains("unavailable"));
        let retry = start_series_read(&mut request, selection(key)).unwrap();
        assert!(!Arc::ptr_eq(&retry, &first));
        assert!(start_series_read(&mut request, selection(key)).is_none());
        let measured = report(Some((Media::default(), 1024)));
        finish_series_read(&ui, &mut request, &retry, Some(&retry), measured);
        assert!(start_series_read(&mut request, selection(key)).is_none());
        let info = series_data.get_technical();
        assert_eq!(info.rows.row_count(), 1);
        assert_eq!(info.rows.row_data(0).unwrap().value, "1 KB");
    }

    #[test]
    fn an_old_failure_cannot_clear_a_new_episode_read_or_its_measurements() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        let key = "Meadow/Season 2/Meadow.S02E01.mkv";
        let old = episode(key);
        let mut request = None;
        let current = start_series_read(&mut request, selection(key)).unwrap();
        let measured = report(Some((
            Media {
                container: "Matroska".into(),
                ..Default::default()
            },
            2048,
        )));
        finish_series_read(&ui, &mut request, &current, Some(&current), measured);
        finish_series_read(&ui, &mut request, &old, Some(&current), report(None));
        assert!(start_series_read(&mut request, selection(key)).is_none());
        let info = ui.global::<SeriesData>().get_technical();
        assert_eq!(info.rows.row_count(), 2);
        assert_eq!(info.rows.row_data(1).unwrap().value, "Matroska");
    }

    #[test]
    fn an_episode_info_check_cannot_overwrite_another_selection_or_a_closed_page() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        let selected = episode("one.mkv");
        let mut request = Some(SeriesRequest(selected.clone()));
        ui.global::<SeriesData>()
            .set_selected_file(selected.key.as_str().into());
        ui.global::<SeriesData>().set_technical(message("Pilot"));
        let details_data = ui.global::<DetailsData>();
        details_data.set_state(crate::MainWindow::bindings::DetailsState {
            visible: true,
            is_episode: true,
            record_key: "two.mkv".into(),
            ..Default::default()
        });
        apply_details_check(
            &ui,
            &mut request,
            Some(selection("one.mkv")),
            "two.mkv",
            None,
        );
        assert!(details_data.get_state().file_missing);
        assert_eq!(ui.global::<SeriesData>().get_technical().note, "Pilot");

        details_data.set_state(crate::MainWindow::bindings::DetailsState {
            visible: false,
            is_episode: true,
            record_key: "one.mkv".into(),
            ..Default::default()
        });
        apply_details_check(
            &ui,
            &mut request,
            Some(selection("one.mkv")),
            "one.mkv",
            None,
        );
        assert_eq!(ui.global::<SeriesData>().get_technical().note, "Pilot");
        assert!(
            request
                .as_ref()
                .unwrap()
                .accepts(&selected, Some(&selected))
        );
    }

    #[test]
    fn a_rescan_retries_an_unavailable_selected_episode_even_with_the_same_fingerprint() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = MainWindow::new().unwrap();
        let old = episode("one.mkv");
        let mut request = Some(SeriesRequest(old.clone()));
        ui.global::<SeriesData>()
            .set_selected_file(old.key.as_str().into());
        ui.global::<SeriesData>().set_technical(report(None).into());
        assert!(!ui.global::<SeriesData>().get_technical().note.is_empty());
        reset_selection(&ui, &mut request, Some(&old.key));
        assert_eq!(ui.global::<SeriesData>().get_selected_file(), "one.mkv");
        assert!(ui.global::<SeriesData>().get_technical().note.is_empty());
        assert!(request.is_none());

        let fresh = episode("one.mkv");
        let active = SeriesRequest(fresh.clone());
        assert!(!active.accepts(&old, Some(&fresh)));
        assert!(active.accepts(&fresh, Some(&fresh)));
    }

    #[test]
    fn changing_or_clearing_the_episode_rejects_late_file_details() {
        let a = episode("one.mkv");
        let b = episode("two.mkv");
        let active = SeriesRequest(b.clone());
        assert!(active.accepts(&b, Some(&b)));
        assert!(!active.accepts(&a, Some(&b)));
        assert!(!active.accepts(&b, None));
        let again = episode("one.mkv");
        assert!(!SeriesRequest(again.clone()).accepts(&a, Some(&again)));
    }

    #[test]
    fn a_changed_file_or_another_library_cannot_supply_the_selected_details() {
        let input = episode("one.mkv");
        let active = SeriesRequest(input.clone());
        let mut changed = episode("one.mkv");
        Arc::get_mut(&mut changed).unwrap().expected.size_bytes = 123;
        assert!(!active.accepts(&input, Some(&changed)));
        let mut switched = episode("one.mkv");
        Arc::get_mut(&mut switched).unwrap().generation += 1;
        assert!(!active.accepts(&input, Some(&switched)));
    }
}
