//! Where a search, a filter or Continue Watching lands inside a show.
use crate::Core::{
    models::{AxonCatalogRecord, AxonDirectoryCatalog},
    shelf::{self, Scope},
};

/// A season's tab in the series panel; episodes with no season (`Episode N` files) are under
/// "Episodes".
pub(crate) fn season_tab(season: Option<u32>) -> String {
    match season {
        Some(0) => "Specials".to_string(),
        Some(season) => format!("Season {season}"),
        None => "Episodes".to_string(),
    }
}

/// The series panel's tab an episode is listed under ("Season 2", "Specials", "Episodes");
/// empty (the first season's) for anything else.
pub(crate) fn episode_tab(catalog: &AxonDirectoryCatalog, episode_key: &str) -> String {
    match catalog.entries.get(episode_key) {
        Some(AxonCatalogRecord::TvSeriesEpisode { season_number, .. }) => {
            season_tab(*season_number)
        }
        _ => String::new(),
    }
}

/// A search lands on the matching copy. Continue Watching uses the same
/// episode as the Next label, including specials and unnumbered seasons.
pub(crate) fn series_landing(
    catalog: &AxonDirectoryCatalog,
    group: &str,
    scope: &Scope,
    query: &str,
) -> (String, Option<String>) {
    if let Ok(Some(key)) = series_action_target(catalog, group, scope, query) {
        return (episode_tab(catalog, key), Some(key.to_owned()));
    }
    (String::new(), None)
}

/// Resolve against the current catalogue. A stale result must not turn a
/// request for one episode into a request to play the start of the show.
pub(crate) fn series_action_target<'a>(
    catalog: &'a AxonDirectoryCatalog,
    group: &str,
    scope: &Scope,
    query: &str,
) -> Result<Option<&'a str>, &'static str> {
    if scope.names_next_episode() {
        // A completed series would normally replay the first episode.
        // Continue Watching has no destination once the show leaves it.
        let episodes = shelf::series_episodes(catalog, group);
        if let Some(key) = shelf::SeriesPlayback::in_order(&episodes).resume_key() {
            return Ok(Some(key));
        }
        return Err("This show is no longer in Continue Watching. Choose another result.");
    }
    if scope.targets_filtered_episode() {
        let mut episodes = shelf::series_episodes(catalog, group);
        let (playback, genre) = shelf::SeriesPlayback::for_scope(&mut episodes, scope);
        if scope.wants_genre(&genre)
            && let Some((key, _)) = shelf::filtered_episodes(&episodes, &playback, scope).target
        {
            return Ok(Some(key.as_str()));
        }
        return Err("This show no longer matches the filter. Choose another result.");
    }
    if *scope != Scope::Everything || query.trim().is_empty() {
        return Ok(None);
    }
    let matches = shelf::episode_search_matches(catalog, group, query);
    if matches.count == 0 {
        return Err("The search results have changed. Choose the episode again.");
    }
    Ok(matches.target.map(|(key, _)| key.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{fixtures::episode, models::SortMode};

    #[test]
    fn a_series_named_extras_keeps_its_seasons_before_its_numbered_special() {
        let mut library = AxonDirectoryCatalog::default();
        let group = "id:tt1000001";
        let next = "Extras/Season 1/Extras.S01E02.mkv";
        let special = "Extras/Specials/Extras.S00E01.mkv";
        for (key, season, n) in [
            ("Extras/Season 1/Extras.S01E01.mkv", 1, 1),
            (next, 1, 2),
            ("Extras/Season 1/Extras.S01E01.sample.mkv", 1, 1),
            (special, 0, 1),
        ] {
            let mut row = episode("tt1000001", "2005", season, n);
            let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut row else {
                unreachable!()
            };
            *show_name = "Extras".into();
            row.set_watched(key.ends_with("S01E01.mkv"));
            library.entries.insert(key.into(), row);
        }
        library.reindex_series();
        for (expected, progress) in [(next, "1/3"), (special, "2/3")] {
            let scope = Scope::ContinueWatching;
            assert_eq!(shelf::partly_watched_count(&library), 1);
            assert_eq!(
                series_action_target(&library, group, &scope, ""),
                Ok(Some(expected))
            );
            assert_eq!(shelf::next_episode(&library, group).unwrap(), expected);
            let covers = shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
            assert_eq!(covers.sections[0].shelves[0].covers[0].progress, progress);
            library.entries.get_mut(expected).unwrap().set_watched(true);
        }
        assert_eq!(shelf::partly_watched_count(&library), 0);
    }

    #[test]
    fn continue_watching_keeps_a_series_whose_own_folder_is_named_extras() {
        let mut library = AxonDirectoryCatalog::default();
        for n in [1, 2] {
            let mut row = episode("tt1000001", "2005", 1, n);
            row.set_watched(n == 1);
            library
                .entries
                .insert(format!("Extras/Show.S01E{n:02}.mkv"), row);
        }
        library.reindex_series();
        assert_eq!(shelf::partly_watched_count(&library), 1);
        assert_eq!(
            series_action_target(&library, "id:tt1000001", &Scope::ContinueWatching, ""),
            Ok(Some("Extras/Show.S01E02.mkv"))
        );
    }
}
