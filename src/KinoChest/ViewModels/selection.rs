//! What is selected and open, identified by file rather than by path. A scan or a match can move,
//! rename or regroup a video while its cover is highlighted or its page is open.
use super::{AppState, CoversData, DetailsData, SeriesData};
use crate::Core::{
    merge,
    models::{AxonCatalogRecord, AxonDirectoryCatalog},
    shelf::{self, landing::season_tab},
};
use crate::MainWindow::bindings::SeriesPanelState;
use slint::ComponentHandle;
use std::collections::{BTreeMap, HashSet};

/// The videos whose files are not in their places (see [`AppState::missing_videos`]).
type MissingVideos = BTreeMap<String, AxonCatalogRecord>;

/// Identify a video before a scan or match changes the catalogue.
/// In a swap its old path can immediately identify a different video.
#[derive(Clone)]
pub(super) struct SelectedVideo {
    key: String,
    before: crate::Core::models::FileFingerprint,
}

impl SelectedVideo {
    pub(super) fn capture(catalog: &AxonDirectoryCatalog, key: &str) -> Option<Self> {
        Some(Self {
            key: key.to_owned(),
            before: *catalog.entries.get(key)?.fingerprint(),
        })
    }

    /// A row of an open page can name a video whose file has left its place.
    pub(super) fn capture_listed(
        catalog: &AxonDirectoryCatalog,
        missing: &MissingVideos,
        key: &str,
    ) -> Option<Self> {
        Self::capture(catalog, key).or_else(|| {
            Some(Self {
                key: key.to_owned(),
                before: *missing.get(key)?.fingerprint(),
            })
        })
    }

    /// The file has left its place. A scan can still find it under another path.
    fn left(&self, missing: &MissingVideos) -> bool {
        missing
            .get(&self.key)
            .is_some_and(|record| *record.fingerprint() == self.before)
    }

    pub(super) fn destination<'a>(
        &'a self,
        catalog: &AxonDirectoryCatalog,
        summary: &'a merge::MergeSummary,
    ) -> Option<&'a str> {
        self.resolve(catalog, summary).map(|(key, _)| key)
    }

    fn resolve<'a, 'b>(
        &'a self,
        catalog: &'b AxonDirectoryCatalog,
        summary: &'a merge::MergeSummary,
    ) -> Option<(&'a str, &'b AxonCatalogRecord)> {
        // Map once. A second hop would follow the next video in a swap.
        let (key, expected) = match summary.relocated.get(&self.key) {
            Some(m) if self.before == m.before => (&m.key, m.after),
            Some(_) => return None,
            None => (&self.key, self.before),
        };
        let current = catalog.entries.get(key)?;
        crate::Core::scanner::cached_file(expected, *current.fingerprint())
            .then_some((key.as_str(), current))
    }

    /// Remember the last Surprise Me pick under its verified path and
    /// current grouping. A replacement becomes eligible immediately.
    fn surprise_destination(
        &self,
        catalog: &AxonDirectoryCatalog,
        summary: &merge::MergeSummary,
    ) -> Option<shelf::NextUp> {
        let (key, row) = self.resolve(catalog, summary)?;
        Some(match catalog.series_links.key(row) {
            Some(series) => shelf::NextUp::Episode {
                series,
                episode: key.into(),
            },
            None => shelf::NextUp::Movie(key.into()),
        })
    }

    /// A successful move may still put the file outside the open show's
    /// current season. Never switch tabs or select a different row for it.
    pub(super) fn episode_destination<'a>(
        &'a self,
        catalog: &AxonDirectoryCatalog,
        summary: &'a merge::MergeSummary,
        panel: &SeriesPanelState,
        tab: &str,
    ) -> Option<&'a str> {
        if !panel.visible {
            return None;
        }
        let shelf::CoverTarget::Series(group) = shelf::cover_target(&panel.cover_key)? else {
            return None;
        };
        let (key, row) = self.resolve(catalog, summary)?;
        (catalog.series_links.key(row).as_deref() == Some(group)
            && season_tab(row.episode_numbers()?.0) == tab)
            .then_some(key)
    }
}

/// A local show's grouping can depend on the folder name. Follow its
/// episodes together, and clear an ambiguous selection if the show split.
#[derive(Clone, Default)]
pub(super) struct SelectedCover {
    series: bool,
    videos: Vec<SelectedVideo>,
}

impl SelectedCover {
    #[cfg(test)]
    fn capture(catalog: &AxonDirectoryCatalog, cover: &str) -> Self {
        Self::capture_views(catalog, cover, None).0
    }

    /// The selection and the open page can refer to different series.
    /// Resolve membership once per episode even when both must follow a move.
    fn capture_views(
        catalog: &AxonDirectoryCatalog,
        cover: &str,
        panel: Option<&str>,
    ) -> (Self, Option<Self>) {
        let panel = panel.filter(|&key| key != cover);
        let mut targets = [None; 2];
        let mut views = [Self::default(), Self::default()];
        for (i, name) in [Some(cover), panel].into_iter().enumerate() {
            match name.and_then(shelf::cover_target) {
                Some(shelf::CoverTarget::Movie(key)) => {
                    views[i].videos.extend(SelectedVideo::capture(catalog, key));
                }
                Some(shelf::CoverTarget::Series(group)) => {
                    views[i].series = true;
                    targets[i] = Some(group);
                }
                None => {}
            }
        }
        if targets.iter().any(Option::is_some) {
            crate::Core::parallel::select(
                catalog
                    .entries
                    .iter()
                    .filter(|(_, row)| row.episode_numbers().is_some()),
                256,
                |(key, row)| {
                    let group = catalog.series_links.key(row)?;
                    let i = targets
                        .iter()
                        .position(|&target| target == Some(group.as_str()))?;
                    Some((
                        i,
                        SelectedVideo {
                            key: key.clone(),
                            before: *row.fingerprint(),
                        },
                    ))
                },
                |(i, video)| views[i].videos.push(video),
            );
        }
        let [selected, separate] = views;
        (selected, panel.map(|_| separate))
    }

    /// Every episode of the show has left its place, as when its folder is renamed.
    fn left(&self, missing: &MissingVideos) -> bool {
        self.series
            && !self.videos.is_empty()
            && self.videos.iter().all(|video| video.left(missing))
    }

    pub(super) fn destination(
        &self,
        catalog: &AxonDirectoryCatalog,
        summary: &merge::MergeSummary,
    ) -> Option<String> {
        if !self.series {
            let (key, row) = self.videos.first()?.resolve(catalog, summary)?;
            return Some(match catalog.series_links.key(row) {
                Some(group) => shelf::series_cover_key(&group),
                None => shelf::movie_cover_key(key),
            });
        }
        // A missing or replaced file no longer votes. One surviving movie
        // or a second series invalidates the selection, even in a later batch.
        let mut group = None;
        crate::Core::parallel::try_project(
            self.videos.iter(),
            128,
            |video| {
                let (_, row) = video.resolve(catalog, summary)?;
                Some(catalog.series_links.key(row))
            },
            |current| match current {
                None => Ok(()),
                Some(Some(name)) if group.as_ref().is_none_or(|g| g == &name) => {
                    group.get_or_insert(name);
                    Ok(())
                }
                _ => Err(()),
            },
        )
        .ok()?;
        group.as_deref().map(shelf::series_cover_key)
    }
}

/// A provider match can replace a local series key even though none of the
/// files moved. Capture the pages actually open at commit time, since the
/// user may have navigated while a search was running.
#[derive(Clone)]
pub(super) struct ViewSelection {
    selected: SelectedCover,
    /// The cover key of the show whose page is open.
    panel: Option<String>,
    separate_panel: Option<SelectedCover>,
    details: Option<SelectedVideo>,
    direct_row: Option<SelectedVideo>,
    episode_position: Option<(Option<u32>, u32)>,
    last_pick: Option<SelectedVideo>,
}

impl ViewSelection {
    /// The views open now. A page that waits for its files keeps what it showed before they left.
    pub(super) fn open(ui: &crate::MainWindow::bindings::MainWindow, st: &AppState) -> Self {
        st.waiting_views
            .clone()
            .and_then(|views| views.still_open(ui))
            .unwrap_or_else(|| Self::capture(ui, &st.catalog, st.browse.last_surprise.as_ref()))
    }

    /// `None` once other pages are open. An info page can have been closed over its show.
    fn still_open(mut self, ui: &crate::MainWindow::bindings::MainWindow) -> Option<Self> {
        let panel = ui.global::<SeriesData>().get_state();
        let details = ui.global::<DetailsData>().get_state();
        if self.panel.as_deref() != panel.visible.then_some(panel.cover_key.as_str()) {
            return None;
        }
        if !details.visible {
            self.details = None;
            self.episode_position = None;
            return Some(self);
        }
        let shown = self.details.as_ref()?.key == details.record_key.as_str();
        shown.then_some(self)
    }

    /// The open show, which can differ from the highlighted cover.
    fn open_show(&self) -> Option<&SelectedCover> {
        self.panel
            .as_ref()
            .map(|_| self.separate_panel.as_ref().unwrap_or(&self.selected))
    }

    /// The page of the show at `cover` stays open until a scan has looked for its files.
    pub(super) fn show_waits(&self, cover: &str, missing: &MissingVideos) -> bool {
        self.panel.as_deref() == Some(cover)
            && self.open_show().is_some_and(|show| show.left(missing))
    }

    fn waits(&self, missing: &MissingVideos) -> bool {
        self.details
            .as_ref()
            .is_some_and(|video| video.left(missing))
            || self.open_show().is_some_and(|show| show.left(missing))
    }

    pub(super) fn capture(
        ui: &crate::MainWindow::bindings::MainWindow,
        catalog: &AxonDirectoryCatalog,
        last_pick: Option<&shelf::NextUp>,
    ) -> Self {
        let cover = ui.global::<CoversData>().get_selected();
        let panel = ui.global::<SeriesData>().get_state();
        let details = ui.global::<DetailsData>().get_state();
        let (selected, separate_panel) = SelectedCover::capture_views(
            catalog,
            &cover,
            panel.visible.then_some(panel.cover_key.as_str()),
        );
        Self {
            selected,
            panel: panel.visible.then(|| panel.cover_key.to_string()),
            separate_panel,
            details: details
                .visible
                .then(|| SelectedVideo::capture(catalog, &details.record_key))
                .flatten(),
            direct_row: None,
            episode_position: if panel.visible && details.visible && details.is_episode {
                catalog
                    .entries
                    .get(details.record_key.as_str())
                    .and_then(AxonCatalogRecord::episode_numbers)
            } else {
                None
            },
            last_pick: last_pick.and_then(|pick| SelectedVideo::capture(catalog, pick.video_key())),
        }
    }

    /// Rebind the shelf and open pages after reindexing, before refreshing
    /// their contents. A split series has no single destination. A page whose
    /// files have left stays open, as the next scan can find them elsewhere.
    pub(super) fn restore(
        &self,
        ui: &crate::MainWindow::bindings::MainWindow,
        catalog: &AxonDirectoryCatalog,
        missing: &MissingVideos,
        summary: &merge::MergeSummary,
    ) -> Option<shelf::NextUp> {
        let details_page = ui.global::<DetailsData>();
        let mut details = details_page.get_state();
        if details.visible {
            match self
                .details
                .as_ref()
                .and_then(|video| video.destination(catalog, summary))
            {
                Some(key) if key != details.record_key.as_str() => {
                    details.record_key = key.into();
                    details.file_missing = false;
                    details_page.set_state(details);
                }
                Some(_) => {}
                None => {
                    let waits = self
                        .details
                        .as_ref()
                        .is_some_and(|video| video.left(missing));
                    details.visible = waits;
                    details.file_missing |= waits;
                    details_page.set_state(details);
                }
            }
        }
        let new_cover = self.selected.destination(catalog, summary);
        let series_page = ui.global::<SeriesData>();
        let mut panel = series_page.get_state();
        if panel.visible {
            let target = match &self.separate_panel {
                Some(series) => series.destination(catalog, summary),
                None => new_cover.clone(),
            };
            match target {
                Some(key) => panel.cover_key = key.into(),
                None => {
                    panel.visible = self.open_show().is_some_and(|show| show.left(missing));
                }
            }
            series_page.set_state(panel);
        }
        ui.global::<CoversData>()
            .set_selected(new_cover.unwrap_or_default().into());
        self.last_pick
            .as_ref()
            .and_then(|pick| pick.surprise_destination(catalog, summary))
    }

    /// Rebinds the open pages to a changed catalogue and remembers those that wait for their files.
    pub(super) fn apply(
        &self,
        ui: &crate::MainWindow::bindings::MainWindow,
        st: &mut AppState,
        summary: &merge::MergeSummary,
    ) {
        st.browse.last_surprise = self.restore(ui, &st.catalog, &st.missing_videos, summary);
        st.waiting_views = self.waits(&st.missing_videos).then(|| self.clone());
    }

    /// Only a direct Fix action on the season still being viewed may
    /// follow a correction without an open Episode Info page.
    pub(super) fn follow_episode_row(
        &mut self,
        ui: &crate::MainWindow::bindings::MainWindow,
        catalog: &AxonDirectoryCatalog,
        key: &str,
    ) {
        let panel = ui.global::<SeriesData>().get_state();
        if !panel.visible || ui.global::<DetailsData>().get_state().visible {
            return;
        }
        let Some(record) = catalog.entries.get(key) else {
            return;
        };
        let Some(group) = catalog.series_links.key(record) else {
            return;
        };
        if panel.cover_key.as_str() != shelf::series_cover_key(&group) {
            return;
        }
        self.episode_position = record.episode_numbers();
        self.direct_row = SelectedVideo::capture(catalog, key);
    }

    /// The page of a show that was corrected as a whole goes on with the show chosen. A file that
    /// could not be looked up still belongs to the old one and does not hold the page back.
    pub(super) fn follow_corrected(&mut self, corrected: &HashSet<String>) {
        let shows = std::iter::once(&mut self.selected).chain(&mut self.separate_panel);
        for show in shows.filter(|show| show.series) {
            if show
                .videos
                .iter()
                .any(|video| corrected.contains(&video.key))
            {
                show.videos.retain(|video| corrected.contains(&video.key));
            }
        }
    }

    /// After restore has verified the open file and its cover, follow a
    /// corrected episode position. Other metadata changes must leave the
    /// season and the reader's scroll position alone.
    pub(super) fn corrected_episode_return(
        &self,
        ui: &crate::MainWindow::bindings::MainWindow,
        catalog: &AxonDirectoryCatalog,
    ) -> Option<(String, &str)> {
        let previous = self.episode_position?;
        let details = ui.global::<DetailsData>().get_state();
        let panel = ui.global::<SeriesData>().get_state();
        if !panel.visible {
            return None;
        }
        let key = if let Some(row) = &self.direct_row {
            if details.visible
                || !crate::Core::rematch::same_file(
                    row.before,
                    *catalog.entries.get(&row.key)?.fingerprint(),
                )
            {
                return None;
            }
            row.key.as_str()
        } else {
            let key = self.details.as_ref()?.key.as_str();
            if !details.visible || details.record_key.as_str() != key {
                return None;
            }
            key
        };
        let record = catalog.entries.get(key)?;
        let position = record.episode_numbers()?;
        if previous == position
            || panel.cover_key.as_str()
                != shelf::series_cover_key(&catalog.series_links.key(record)?)
        {
            return None;
        }
        Some((season_tab(position.0), key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        fixtures::{catalog, episode, movie},
        models::FileFingerprint,
    };
    use crate::ViewModels::{details::page::build_details_state, series::page::build_series_panel};

    #[test]
    fn open_info_and_highlight_follow_swaps_once_then_clear_on_replacement() {
        let mut cat = catalog();
        for (key, id) in [("a.mkv", 1), ("b.mkv", 2)] {
            let row = cat.entries.get_mut(key).unwrap();
            row.set_fingerprint(row.fingerprint().with_object(Some([1, id])));
        }
        let info = SelectedVideo::capture(&cat, "a.mkv").unwrap();
        let highlight = SelectedCover::capture(&cat, &shelf::movie_cover_key("b.mkv"));
        let mut changes = merge::MergeSummary::default();
        let mut a = cat.entries.remove("a.mkv").unwrap();
        let b = cat.entries.remove("b.mkv").unwrap();
        for (from, to, row) in [("a.mkv", "b.mkv", &a), ("b.mkv", "a.mkv", &b)] {
            let fp = *row.fingerprint();
            changes.relocated.insert(
                from.to_owned(),
                merge::Relocation {
                    key: to.into(),
                    before: fp,
                    after: fp,
                },
            );
        }
        a.set_raw_filename("b.mkv".into());
        cat.entries.insert("b.mkv".into(), a);
        cat.entries.insert("a.mkv".into(), b);
        let key = info.destination(&cat, &changes).unwrap();
        assert_eq!(key, "b.mkv");
        let state = build_details_state(&cat, key, false, None).unwrap();
        assert!(state.headline.starts_with("Alpha"));
        assert_eq!(state.raw_filename, "b.mkv");
        assert_eq!(
            highlight.destination(&cat, &changes),
            Some(shelf::movie_cover_key("a.mkv"))
        );
        let row = cat.entries.get_mut(key).unwrap();
        row.set_fingerprint(row.fingerprint().with_object(Some([1, 9])));
        assert_eq!(info.destination(&cat, &changes), None);
        cat.entries.remove("a.mkv");
        assert_eq!(highlight.destination(&cat, &changes), None);
    }

    #[test]
    fn surprise_me_avoids_the_swapped_file_but_allows_a_replacement() {
        use crate::Core::shelf::NextUp;
        let mut cat = catalog();
        let movie_key = "a.mkv";
        let episode_key = "s1e1.mkv";
        let mut changes = merge::MergeSummary::default();
        for (from, to, id) in [(movie_key, episode_key, 1), (episode_key, movie_key, 2)] {
            let row = cat.entries.get_mut(from).unwrap();
            let fp = FileFingerprint {
                size_bytes: 100,
                modified_unix_secs: 1,
                object: Some([1, id]),
                ..Default::default()
            };
            row.set_fingerprint(fp);
            changes.relocated.insert(
                from.into(),
                merge::Relocation {
                    key: to.into(),
                    before: fp,
                    after: fp,
                },
            );
        }
        let previous = NextUp::Episode {
            series: "tvdb:42".into(),
            episode: episode_key.into(),
        };
        let last = SelectedVideo::capture(&cat, previous.video_key()).unwrap();
        let film = SelectedVideo::capture(&cat, movie_key).unwrap();
        let movie = cat.entries.remove(movie_key).unwrap();
        let episode = cat.entries.insert(episode_key.into(), movie).unwrap();
        cat.entries.insert(movie_key.into(), episode);
        cat.reindex_series();
        let choices = [
            NextUp::Episode {
                series: "id:tt1000001".into(),
                episode: movie_key.into(),
            },
            NextUp::Movie(episode_key.into()),
        ];
        let moved = last.surprise_destination(&cat, &changes).unwrap();
        assert_eq!(moved, choices[0]);
        assert_eq!(
            film.surprise_destination(&cat, &changes).as_ref(),
            Some(&choices[1])
        );
        assert_eq!(
            shelf::surprise_pick(&choices, 0, Some(&moved)),
            Some(&choices[1])
        );

        let last = SelectedVideo::capture(&cat, moved.video_key()).unwrap();
        let row = cat.entries.get_mut(moved.video_key()).unwrap();
        row.set_fingerprint(row.fingerprint().with_object(Some([1, 9])));
        let previous = last.surprise_destination(&cat, &Default::default());
        assert_eq!(previous, None);
        assert_eq!(
            shelf::surprise_pick(&choices, 0, previous.as_ref()),
            Some(&choices[0])
        );
    }

    /// Gives every video its own file, as a drive that numbers its files does.
    fn numbered(mut catalog: AxonDirectoryCatalog) -> AxonDirectoryCatalog {
        for (id, row) in (1..).zip(catalog.entries.values_mut()) {
            row.set_fingerprint(row.fingerprint().with_object(Some([1, id])));
        }
        catalog.reindex_series();
        catalog
    }

    /// Takes the videos out of the catalogue, as a check of their files does once they have left.
    fn take_out(catalog: &mut AxonDirectoryCatalog, keys: &[&str]) -> MissingVideos {
        let missing = keys
            .iter()
            .map(|key| catalog.entries.remove_entry(*key).unwrap())
            .collect();
        catalog.reindex_series();
        missing
    }

    /// Puts a missing video back under the name a scan found it by.
    fn found(
        catalog: &mut AxonDirectoryCatalog,
        missing: &mut MissingVideos,
        summary: &mut merge::MergeSummary,
        from: &str,
        to: &str,
    ) {
        let row = missing.remove(from).unwrap();
        let stamp = *row.fingerprint();
        summary.relocated.insert(
            from.into(),
            merge::Relocation {
                key: to.into(),
                before: stamp,
                after: stamp,
            },
        );
        catalog.entries.insert(to.into(), row);
        catalog.reindex_series();
    }

    #[test]
    fn an_open_info_page_waits_for_its_renamed_file_and_follows_it() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = crate::MainWindow::bindings::MainWindow::new().unwrap();
        let mut cat = numbered(catalog());
        let page = ui.global::<DetailsData>();
        page.set_state(build_details_state(&cat, "a.mkv", false, None).unwrap());
        let nothing = merge::MergeSummary::default();
        let views = ViewSelection::capture(&ui, &cat, None);
        let mut missing = take_out(&mut cat, &["a.mkv"]);
        views.restore(&ui, &cat, &missing, &nothing);
        let shown = page.get_state();
        assert!(shown.visible && shown.file_missing && views.waits(&missing));
        assert_eq!(shown.record_key, "a.mkv");
        // A captured page is the one to go by only while it is the one on screen.
        let mut other = shown.clone();
        other.record_key = "b.mkv".into();
        page.set_state(other);
        assert!(views.clone().still_open(&ui).is_none());
        page.set_state(shown);
        let views = views.still_open(&ui).unwrap();

        // A different file at the old path is not the one the page shows.
        let mut replaced = missing.clone();
        let row = replaced.get_mut("a.mkv").unwrap();
        row.set_fingerprint(row.fingerprint().with_object(Some([1, 90])));
        assert!(!views.waits(&replaced));

        let mut summary = merge::MergeSummary::default();
        found(
            &mut cat,
            &mut missing,
            &mut summary,
            "a.mkv",
            "Films/Alpha.mkv",
        );
        views.restore(&ui, &cat, &missing, &summary);
        let shown = page.get_state();
        assert!(shown.visible && !shown.file_missing && !views.waits(&missing));
        assert_eq!(shown.record_key, "Films/Alpha.mkv");

        // Once a scan has taken a deleted file out, its page closes.
        let views = ViewSelection::capture(&ui, &cat, None);
        let mut missing = take_out(&mut cat, &["Films/Alpha.mkv"]);
        views.restore(&ui, &cat, &missing, &nothing);
        assert!(page.get_state().visible);
        missing.clear();
        views.restore(&ui, &cat, &missing, &nothing);
        assert!(!page.get_state().visible);
    }

    #[test]
    fn an_open_show_waits_until_a_scan_has_looked_for_all_its_files() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = crate::MainWindow::bindings::MainWindow::new().unwrap();
        let mut cat = numbered(catalog());
        let cover = shelf::series_cover_key("id:tt1000001");
        let panel = build_series_panel(&cat, "id:tt1000001", "Season 1", |_| None).unwrap();
        let page = ui.global::<SeriesData>();
        page.set_state(panel.state);
        ui.global::<CoversData>()
            .set_selected(shelf::movie_cover_key("b.mkv").into());
        let info = ui.global::<DetailsData>();
        info.set_state(build_details_state(&cat, "s1e2.mkv", false, None).unwrap());
        let nothing = merge::MergeSummary::default();
        let views = ViewSelection::capture(&ui, &cat, None);
        let mut missing = take_out(&mut cat, &["s1e1.mkv", "s1e2.mkv"]);
        views.restore(&ui, &cat, &missing, &nothing);
        assert!(page.get_state().visible && info.get_state().visible);
        assert_eq!(page.get_state().cover_key.as_str(), cover);
        assert!(views.show_waits(&cover, &missing));
        assert!(!views.show_waits(&shelf::movie_cover_key("b.mkv"), &missing));
        assert_eq!(
            ui.global::<CoversData>().get_selected().as_str(),
            shelf::movie_cover_key("b.mkv")
        );

        // Closing the episode in front leaves the show waiting on its own.
        info.set_state(Default::default());
        let views = views.still_open(&ui).unwrap();
        assert!(views.waits(&missing));
        let mut summary = merge::MergeSummary::default();
        for (from, to) in [
            ("s1e1.mkv", "Show (2019)/s1e1.mkv"),
            ("s1e2.mkv", "Show (2019)/s1e2.mkv"),
        ] {
            found(&mut cat, &mut missing, &mut summary, from, to);
        }
        views.restore(&ui, &cat, &missing, &summary);
        assert!(page.get_state().visible && !views.waits(&missing));
        assert_eq!(page.get_state().cover_key.as_str(), cover);

        // With one episode left, the page goes on with that one.
        let views = ViewSelection::capture(&ui, &cat, None);
        let missing = take_out(&mut cat, &["Show (2019)/s1e1.mkv"]);
        views.restore(&ui, &cat, &missing, &nothing);
        assert!(page.get_state().visible && !views.waits(&missing));
        let views = ViewSelection::capture(&ui, &cat, None);
        take_out(&mut cat, &["Show (2019)/s1e2.mkv"]);
        views.restore(&ui, &cat, &Default::default(), &nothing);
        assert!(!page.get_state().visible);
    }

    #[test]
    fn the_highlighted_episode_and_open_info_follow_different_files_in_a_swap() {
        let mut cat = catalog();
        let first = "s1e1.mkv";
        let second = "s1e2.mkv";
        for (key, number) in [(first, 1), (second, 2)] {
            let row = cat.entries.get_mut(key).unwrap();
            row.set_fingerprint(FileFingerprint {
                size_bytes: 100,
                modified_unix_secs: 1,
                object: Some([1, number]),
                ..Default::default()
            });
        }
        let selected = SelectedVideo::capture(&cat, first).unwrap();
        let info = SelectedVideo::capture(&cat, second).unwrap();
        let mut changes = merge::MergeSummary::default();
        let one = cat.entries.remove(first).unwrap();
        let two = cat.entries.remove(second).unwrap();
        for (from, to, mut row) in [(first, second, one), (second, first, two)] {
            let fp = *row.fingerprint();
            changes.relocated.insert(
                from.into(),
                merge::Relocation {
                    key: to.into(),
                    before: fp,
                    after: fp,
                },
            );
            row.set_raw_filename(to.into());
            cat.entries.insert(to.into(), row);
        }
        cat.reindex_series();
        let panel = build_series_panel(&cat, "id:tt1000001", "Season 1", |_| None).unwrap();
        let key = selected
            .episode_destination(&cat, &changes, &panel.state, "Season 1")
            .unwrap();
        assert_eq!(key, second);
        assert_eq!(panel.index[key], 0);
        assert_eq!(info.destination(&cat, &changes), Some(first));
    }

    #[test]
    fn a_series_highlight_requires_the_same_file_and_an_open_matching_season() {
        let mut cat = catalog();
        let key = "s1e1.mkv";
        let fp = FileFingerprint {
            size_bytes: 100,
            modified_unix_secs: 1,
            object: Some([1, 7]),
            ..Default::default()
        };
        cat.entries.get_mut(key).unwrap().set_fingerprint(fp);
        let selected = SelectedVideo::capture(&cat, key).unwrap();
        let changes = merge::MergeSummary::default();
        let mut panel = build_series_panel(&cat, "id:tt1000001", "Season 1", |_| None)
            .unwrap()
            .state;
        let target = |cat: &AxonDirectoryCatalog, panel: &SeriesPanelState, tab: &str| {
            selected.episode_destination(cat, &changes, panel, tab)
        };
        assert_eq!(target(&cat, &panel, "Season 1"), Some(key));
        assert_eq!(target(&cat, &panel, "Season 2"), None);
        panel.visible = false;
        assert_eq!(target(&cat, &panel, "Season 1"), None);
        panel.visible = true;
        panel.cover_key = shelf::series_cover_key("id:tt1000002").into();
        assert_eq!(target(&cat, &panel, "Season 1"), None);
        panel.cover_key = shelf::series_cover_key("id:tt1000001").into();
        // Replacement at the same path with the same size and timestamp.
        cat.entries
            .get_mut(key)
            .unwrap()
            .set_fingerprint(fp.with_object(Some([1, 8])));
        assert_eq!(target(&cat, &panel, "Season 1"), None);
        cat.entries.remove(key);
        assert_eq!(target(&cat, &panel, "Season 1"), None);
    }

    #[test]
    fn direct_row_fix_follows_the_verified_file_without_opening_episode_info() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = crate::MainWindow::bindings::MainWindow::new().unwrap();
        let mut cat = catalog();
        let key = "s1e2.mkv";
        let fp = FileFingerprint {
            size_bytes: 100,
            modified_unix_secs: 11,
            object: Some([2, 3]),
            ..Default::default()
        };
        cat.entries.get_mut(key).unwrap().set_fingerprint(fp);
        let panel = build_series_panel(&cat, "id:tt1000001", "Season 1", |_| None).unwrap();
        ui.global::<CoversData>()
            .set_selected(panel.state.cover_key.clone());
        ui.global::<SeriesData>().set_state(panel.state);
        let mut selection = ViewSelection::capture(&ui, &cat, None);
        selection.follow_episode_row(&ui, &cat, key);
        assert_eq!(selection.corrected_episode_return(&ui, &cat), None);
        let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_number,
            ..
        } = cat.entries.get_mut(key).unwrap()
        else {
            unreachable!()
        };
        *season_number = Some(2);
        *episode_number = 1;
        cat.reindex_series();
        selection.restore(&ui, &cat, &Default::default(), &Default::default());
        let details = ui.global::<DetailsData>();
        assert!(!details.get_state().visible);
        assert_eq!(
            selection.corrected_episode_return(&ui, &cat),
            Some(("Season 2".into(), key))
        );
        details.set_state(build_details_state(&cat, "s1e1.mkv", false, None).unwrap());
        assert_eq!(selection.corrected_episode_return(&ui, &cat), None);
        details.set_state(Default::default());
        cat.entries
            .get_mut(key)
            .unwrap()
            .set_fingerprint(fp.with_object(Some([2, 4])));
        assert_eq!(selection.corrected_episode_return(&ui, &cat), None);
    }

    #[test]
    fn corrected_episode_return_follows_only_the_open_file_on_its_own_show() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = crate::MainWindow::bindings::MainWindow::new().unwrap();
        let mut cat = catalog();
        let key = "s1e2.mkv";
        let panel = build_series_panel(&cat, "id:tt1000001", "Season 1", |_| None).unwrap();
        ui.global::<CoversData>()
            .set_selected(panel.state.cover_key.clone());
        let series_page = ui.global::<SeriesData>();
        series_page.set_state(panel.state);
        let details_page = ui.global::<DetailsData>();
        details_page.set_state(build_details_state(&cat, key, false, None).unwrap());
        let selection = ViewSelection::capture(&ui, &cat, None);
        assert_eq!(selection.corrected_episode_return(&ui, &cat), None);
        for (season, tab) in [
            (Some(1), "Season 1"),
            (Some(2), "Season 2"),
            (Some(0), "Specials"),
            (None, "Episodes"),
        ] {
            let AxonCatalogRecord::TvSeriesEpisode {
                season_number,
                episode_number,
                ..
            } = cat.entries.get_mut(key).unwrap()
            else {
                unreachable!()
            };
            *season_number = season;
            *episode_number = 3;
            cat.reindex_series();
            selection.restore(&ui, &cat, &Default::default(), &Default::default());
            assert_eq!(
                selection.corrected_episode_return(&ui, &cat),
                Some((tab.to_string(), key))
            );
        }
        let mut panel = series_page.get_state();
        panel.cover_key = shelf::series_cover_key("id:tt2000002").into();
        series_page.set_state(panel);
        assert_eq!(selection.corrected_episode_return(&ui, &cat), None);
        selection.restore(&ui, &cat, &Default::default(), &Default::default());
        details_page.set_state(Default::default());
        assert_eq!(selection.corrected_episode_return(&ui, &cat), None);
    }

    #[test]
    fn matching_a_local_show_keeps_the_cover_episode_and_season_together() {
        let _window = crate::MainWindow::offscreen::offscreen_window();
        let ui = crate::MainWindow::bindings::MainWindow::new().unwrap();
        let mut catalog = AxonDirectoryCatalog::default();
        for season in [1, 3] {
            let key = format!("Show.S{season:02}E05.mkv");
            let mut row = episode("", "", season, 5);
            row.set_file_path(format!("/library/{key}"));
            row.set_fingerprint(FileFingerprint {
                size_bytes: 128,
                modified_unix_secs: 10,
                object: Some([1, season as u64]),
                ..Default::default()
            });
            catalog.entries.insert(key, row);
        }
        catalog.reindex_series();
        let key = "Show.S03E05.mkv";
        let local = catalog.series_links.key(&catalog.entries[key]).unwrap();
        let panel = build_series_panel(&catalog, &local, "Season 3", |_| None).unwrap();
        let series_data = ui.global::<SeriesData>();
        series_data.set_state(panel.state);
        let covers = ui.global::<CoversData>();
        covers.set_selected(shelf::series_cover_key(&local).into());
        let details_data = ui.global::<DetailsData>();
        details_data.set_state(build_details_state(&catalog, key, false, None).unwrap());
        let last = shelf::NextUp::Episode {
            series: local.clone(),
            episode: key.into(),
        };
        let selection = ViewSelection::capture(&ui, &catalog, Some(&last));
        for row in catalog.entries.values_mut() {
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                ..
            } = row
            else {
                unreachable!()
            };
            *series_imdb_id = "tt1000001".into();
            *series_imdb_url = crate::Core::omdb::imdb_title_url(series_imdb_id);
        }
        catalog.reindex_series();
        let summary = merge::MergeSummary::default();
        let next = selection.restore(&ui, &catalog, &Default::default(), &summary);
        let expected = shelf::series_cover_key("id:tt1000001");
        assert_eq!(covers.get_selected().as_str(), expected);
        let panel = series_data.get_state();
        assert!(panel.visible);
        assert_eq!(panel.cover_key.as_str(), expected);
        assert_eq!(panel.tab_index, 1);
        assert!(details_data.get_state().visible);
        assert_eq!(details_data.get_state().record_key, key);
        assert_eq!(
            next,
            Some(shelf::NextUp::Episode {
                series: "id:tt1000001".into(),
                episode: key.into()
            })
        );

        // A later split has no unique cover. The specific file still has
        // its own page, and neither of the two shows can claim the other.
        let selection = ViewSelection::capture(&ui, &catalog, next.as_ref());
        if let Some(AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            ..
        }) = catalog.entries.get_mut(key)
        {
            *series_imdb_id = "tt1000002".into();
            *series_imdb_url = crate::Core::omdb::imdb_title_url(series_imdb_id);
        }
        catalog.reindex_series();
        selection.restore(&ui, &catalog, &Default::default(), &summary);
        assert!(covers.get_selected().is_empty());
        assert!(!series_data.get_state().visible);
        assert!(details_data.get_state().visible);
        assert_eq!(details_data.get_state().record_key, key);
    }

    #[test]
    fn selection_and_open_series_follow_independent_groups_beyond_one_window() {
        crate::Core::resources::worker_limit();
        let mut catalog = AxonDirectoryCatalog::default();
        let count = crate::Core::parallel::ROW_BATCH + 3;
        let stamp = |n: usize| FileFingerprint {
            size_bytes: 500,
            modified_unix_secs: 100,
            object: Some([1, n as u64]),
            ..Default::default()
        };
        for n in 1..=count {
            let mut record = episode("tt1000001", "2024", 1, n as u32);
            record.set_fingerprint(stamp(n));
            catalog.entries.insert(format!("A-{n:05}.mkv"), record);
        }
        let mut other = episode("tt1000002", "2019", 1, 1);
        other.set_fingerprint(stamp(count + 1));
        catalog.entries.insert("Z.mkv".into(), other.clone());
        let cover = shelf::series_cover_key("id:tt1000001");
        let page = shelf::series_cover_key("id:tt1000002");
        let (selected, open) = SelectedCover::capture_views(&catalog, &cover, Some(&page));
        let open = open.unwrap();
        assert_eq!(selected.videos.len(), count);
        assert!(selected.videos.windows(2).all(|v| v[0].key < v[1].key));
        assert_eq!(open.videos.len(), 1);
        let summary = merge::MergeSummary::default();
        let last = format!("A-{count:05}.mkv");
        // A replacement no longer belongs to the old selection. A real
        // split on that same last row must clear just the affected cover.
        catalog.entries.insert(last.clone(), other);
        assert_eq!(selected.destination(&catalog, &summary), Some(cover));
        catalog
            .entries
            .get_mut(&last)
            .unwrap()
            .set_fingerprint(stamp(count));
        assert_eq!(selected.destination(&catalog, &summary), None);
        assert_eq!(open.destination(&catalog, &summary), Some(page.clone()));
        let mut film = movie("One", "2001", "", false);
        film.set_fingerprint(stamp(count));
        catalog.entries.insert(last, film);
        assert_eq!(selected.destination(&catalog, &summary), None);
        assert_eq!(open.destination(&catalog, &summary), Some(page));
    }

    #[test]
    fn series_and_movie_selection_share_the_panel_only_for_the_same_cover() {
        let catalog = catalog();
        let film = shelf::movie_cover_key("a.mkv");
        let show = shelf::series_cover_key("id:tt1000001");
        let summary = merge::MergeSummary::default();
        for (selected, panel) in [(&film, &show), (&show, &film), (&show, &show)] {
            let (captured, extra) = SelectedCover::capture_views(&catalog, selected, Some(panel));
            assert_eq!(
                captured.destination(&catalog, &summary).as_ref(),
                Some(selected)
            );
            assert_eq!(extra.is_none(), selected == panel);
            if let Some(extra) = extra {
                assert_eq!(extra.destination(&catalog, &summary).as_ref(), Some(panel));
            }
        }
    }

    #[test]
    fn a_local_series_cover_follows_the_folder_but_never_guesses_after_a_split() {
        let mut cat = AxonDirectoryCatalog::default();
        for n in 1..=2 {
            let key = format!("Old/Show.S01E{n:02}.mkv");
            let mut row = episode("", "", 1, n);
            row.set_file_path(format!("/library/{key}"));
            row.set_fingerprint(FileFingerprint {
                size_bytes: 100,
                modified_unix_secs: 1,
                object: Some([1, n as u64]),
                ..Default::default()
            });
            cat.entries.insert(key, row);
        }
        cat.reindex_series();
        let cover = |c: &AxonDirectoryCatalog| {
            shelf::series_cover_key(
                &c.series_links
                    .key(c.entries.first_key_value().unwrap().1)
                    .unwrap(),
            )
        };
        let original = cover(&cat);
        let page = SelectedCover::capture(&cat, &original);
        let highlighted = SelectedVideo::capture(&cat, "Old/Show.S01E02.mkv").unwrap();
        let mut changes = merge::MergeSummary::default();
        for from in cat.entries.keys().cloned().collect::<Vec<_>>() {
            let mut row = cat.entries.remove(&from).unwrap();
            let key = from.replace("Old/", "New/");
            let fp = *row.fingerprint();
            row.set_file_path(format!("/library/{key}"));
            changes.relocated.insert(
                from,
                merge::Relocation {
                    key: key.clone(),
                    before: fp,
                    after: fp,
                },
            );
            cat.entries.insert(key, row);
            cat.reindex_series();
            if changes.relocated.len() == 1 {
                assert_eq!(page.destination(&cat, &changes), None);
            }
        }
        assert_ne!(original, cover(&cat));
        assert_eq!(page.destination(&cat, &changes), Some(cover(&cat)));
        let panel = SeriesPanelState {
            visible: true,
            cover_key: cover(&cat).into(),
            ..Default::default()
        };
        assert_eq!(
            highlighted.episode_destination(&cat, &changes, &panel, "Season 1"),
            Some("New/Show.S01E02.mkv")
        );
    }
}
