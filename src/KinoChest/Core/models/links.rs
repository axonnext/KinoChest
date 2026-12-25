//! Which episodes belong to one show, by the services' IDs and by the folders they are in.
use super::*;

/// A show's providers can identify different subsets of its episodes. Join only
/// IDs explicitly linked on at least one episode. This per-library index is
/// rebuilt when membership changes and is never written to the catalogue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesLinks {
    providers: std::collections::HashMap<String, String>,
    // Only for grouping files in the library. A confirmed episode is never
    // evidence for assigning a provider ID, poster or rating to its siblings.
    local: std::collections::HashMap<String, String>,
    // Both records are local, with one unambiguous start year between them.
    // A chosen genre can follow the show without inheriting provider data.
    by_year: std::collections::HashMap<String, String>,
}

/// Native IDs are positive decimal numbers. Ignore padding for comparisons
/// and preserve the original provider fields in the catalogue.
pub(crate) fn native_id(raw: &str) -> Option<u64> {
    let digits = raw.trim();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&id| id > 0)
}

/// A folder named after a show can contain a mix of dated and undated
/// filenames. Only a single, consistent start year can resolve that split.
/// The link is for browsing, never a source for writing episode metadata.
#[derive(Default)]
pub(crate) struct ShowFolder {
    title: String,
    year: Option<u32>,
    local_years: std::collections::HashSet<u32>,
    dated: Option<String>,
    undated: Option<String>,
    conflict: bool,
}

impl ShowFolder {
    pub(crate) fn new(dir: &Path) -> Self {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            return Self::default();
        };
        let parsed = crate::Core::release_name::read_folder(name);
        Self {
            title: shelf::search_key(parsed.title.trim()),
            year: parsed.year,
            ..Default::default()
        }
    }

    // Directory names and title keys are compared in exactly the same
    // way in the preview and in the catalogue, including case and accents.
    pub(crate) fn observe(&mut self, name: &str, year: u32, key: &str) {
        if name != self.title || scores::missing(name) {
            return;
        }
        let slot = if year == 0 {
            &mut self.undated
        } else {
            self.local_years.insert(year);
            &mut self.dated
        };
        if let Some(first) = slot {
            self.conflict |= first != key;
        } else {
            *slot = Some(key.to_owned());
        }
    }

    pub(crate) fn local_link(&self) -> Option<(&str, &str)> {
        if self.conflict
            || self.local_years.len() != 1
            || self
                .year
                .is_some_and(|year| !self.local_years.contains(&year))
        {
            return None;
        }
        Some((self.undated.as_deref()?, self.dated.as_deref()?))
    }
}

impl SeriesLinks {
    pub(crate) fn build<'a>(
        records: impl Iterator<Item = &'a AxonCatalogRecord> + Clone,
        root: &Path,
    ) -> Self {
        use std::collections::{HashMap, HashSet};
        let mut neighbours: HashMap<String, HashSet<String>> = HashMap::new();
        parallel::project(
            records.clone(),
            512,
            |record| {
                let AxonCatalogRecord::TvSeriesEpisode {
                    series_imdb_id: imdb,
                    series_tvdb_id: tvdb,
                    series_tmdb_id: tmdb,
                    ..
                } = record
                else {
                    return None;
                };
                let (imdb, tvdb, tmdb) = (imdb.trim(), tvdb.trim(), tmdb.trim());
                if [imdb, tvdb, tmdb].iter().filter(|s| !s.is_empty()).count() < 2 {
                    return None;
                }
                // A placeholder from a third provider must neither join shows
                // nor hide an agreement or conflict between the two valid IDs.
                Some([
                    imdb_data::valid_title_id(imdb).then(|| format!("id:{imdb}")),
                    native_id(tvdb).map(|id| format!("tvdb:{id}")),
                    native_id(tmdb).map(|id| format!("tmdb:{id}")),
                ])
            },
            |ids| {
                let Some(ids) = ids else { return };
                let mut ids = ids.into_iter().flatten();
                let Some(first) = ids.next() else { return };
                for other in ids {
                    neighbours
                        .entry(first.clone())
                        .or_default()
                        .insert(other.clone());
                    neighbours.entry(other).or_default().insert(first.clone());
                }
            },
        );
        let mut links = HashMap::new();
        let mut visited = HashSet::new();
        for start in neighbours.keys() {
            if !visited.insert(start) {
                continue;
            }
            let mut stack = vec![start];
            let mut members = Vec::new();
            let mut providers = HashSet::new();
            while let Some(id) = stack.pop() {
                members.push(id);
                providers.insert(id.split_once(':').unwrap().0);
                for next in &neighbours[id] {
                    if visited.insert(next) {
                        stack.push(next);
                    }
                }
            }
            // A conflict at either end of a chain makes all its aliases ambiguous.
            if providers.len() != members.len() {
                continue;
            }
            let Some(&best) = members.iter().min_by_key(|id| {
                if id.starts_with("id:") {
                    0
                } else if id.starts_with("tvdb:") {
                    1
                } else {
                    2
                }
            }) else {
                continue;
            };
            for member in members {
                if member != best {
                    links.insert(member.clone(), best.clone());
                }
            }
        }
        let mut index = Self {
            providers: links,
            ..Self::default()
        };
        index.link_partial_series(records, root);
        index
    }

    /// Keep local episodes on the same card as verified siblings. Automatic
    /// matches need a named show folder and consistent filenames. Only a
    /// manual approval can also account for a translated or corrected title.
    /// Conflicting IDs, including hidden records, veto the association.
    fn link_partial_series<'a>(
        &mut self,
        records: impl Iterator<Item = &'a AxonCatalogRecord> + Clone,
        root: &Path,
    ) {
        use crate::Core::imdb_data::verified_identity;
        use std::collections::{HashMap, HashSet};
        let mut folders = HashMap::new();
        let mut matched_folders = HashSet::new();
        let mut pending = Vec::new();
        parallel::project(
            records.clone(),
            256,
            |row| {
                let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = row else {
                    return None;
                };
                let dir = show_folder(row.file_path());
                if dir.as_os_str().is_empty() {
                    return None;
                }
                let local = imdb_data::tv::eligible(row).then(|| {
                    (
                        shelf::search_key(show_name.trim()),
                        row.start_year_num(),
                        row.series_group_key(),
                    )
                });
                Some((row, dir, local))
            },
            |episode| {
                let Some((row, dir, local)) = episode else {
                    return;
                };
                let Some((name, year, key)) = local else {
                    // Existing provider identities and manually corrected rows
                    // need the stronger checks below, even when hidden.
                    matched_folders.insert(dir);
                    return;
                };
                let folder = folders.entry(dir).or_insert_with(|| ShowFolder::new(dir));
                if let Some(key) = key {
                    folder.observe(&name, year, &key);
                }
                pending.push((row, dir, name, year));
            },
        );
        for (dir, folder) in &folders {
            if !matched_folders.contains(dir)
                && let Some((undated, dated)) = folder.local_link()
            {
                self.by_year.insert(undated.to_owned(), dated.to_owned());
            }
        }
        // Only inspect provider filenames where there is a possible link.
        folders.retain(|dir, _| matched_folders.contains(dir));
        if folders.is_empty() {
            return;
        }
        // Keep all productions (None) separate from those missing their
        // start year (Some(0)). An undated rival cannot rule itself out
        // just because the local episode has a year.
        #[derive(Default)]
        struct Candidate {
            group: Option<String>,
            approved: bool,
            automatic_year: Option<u32>,
            conflict: bool,
        }
        struct Evidence<'a> {
            dir: &'a Path,
            folder: &'a ShowFolder,
            group: String,
            year: u32,
            name: String,
            original: String,
            consistent: bool,
            automatic: bool,
            invalid: bool,
            approved: bool,
        }
        let mut choices = HashMap::new();
        parallel::project(
            records,
            128,
            |row| {
                let AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    file_path,
                    season_number,
                    episode_number,
                    series_tvdb_id,
                    episode_tvdb_id,
                    series_tmdb_id,
                    episode_tmdb_id,
                    series_imdb_id,
                    series_imdb_url,
                    episode_imdb_id,
                    episode_imdb_url,
                    manual_match,
                    ..
                } = row
                else {
                    return None;
                };
                let dir = show_folder(file_path);
                let folder = folders.get(dir)?;
                if !row.has_match() {
                    return None;
                }
                let group = self.identity_key(row)?;
                let series = verified_identity(series_imdb_id, series_imdb_url);
                let episode = verified_identity(episode_imdb_id, episode_imdb_url);
                let verified = imdb_data::valid_title_id(series_imdb_id.trim())
                    && matches!((series, episode),
                        (Some(Some(parent)), Some(Some(child))) if parent != child
                    );
                // An episode can be fully identified by TVDb or TMDB before
                // IMDb supplies either page. Require a pair from one service,
                // and never bypass a malformed or contradictory IMDb reference.
                let paired = matches!(
                    (series, episode),
                    (Some(None), Some(_)) | (Some(_), Some(None))
                ) && [
                    (series_tvdb_id, episode_tvdb_id),
                    (series_tmdb_id, episode_tmdb_id),
                ]
                .iter()
                .any(|(show, child)| native_id(show).is_some() && native_id(child).is_some());
                let year = row.start_year_num();
                let name = shelf::search_key(show_name.trim());
                let path = Path::new(file_path);
                let parsed = parser::parse_video_path(path, Some(root));
                let original = shelf::search_key(parsed.title.trim());
                let consistent =
                    parser::may_name(path, Some(root), *season_number, *episode_number)
                        && parsed
                            .year
                            .as_deref()
                            .is_none_or(|y| shelf::year_number(y) == year);
                let automatic = ((verified && !*manual_match) || paired)
                    && year != 0
                    && consistent
                    && original == name
                    && folder.title == name
                    && folder.year.is_none_or(|y| y == year);
                Some(Evidence {
                    dir,
                    folder,
                    group,
                    year,
                    name,
                    original,
                    consistent,
                    automatic,
                    invalid: series.is_none(),
                    approved: verified && *manual_match,
                })
            },
            |evidence| {
                let Some(Evidence {
                    dir,
                    folder,
                    group,
                    year,
                    name,
                    original,
                    consistent,
                    automatic,
                    invalid,
                    approved,
                }) = evidence
                else {
                    return;
                };
                let mut consider = |name: &str| {
                    for stamp in [None, Some(year)] {
                        let candidate = choices
                            .entry((dir, name.to_owned(), stamp))
                            .or_insert_with(Candidate::default);
                        let first = candidate.group.get_or_insert_with(|| group.clone());
                        candidate.conflict |= invalid || *first != group;
                        // A manual choice identifies the selected files only.
                        // It cannot settle an undated file between two remakes.
                        let ambiguous = stamp.is_none()
                            && name == folder.title
                            && folder.local_years.iter().any(|other| *other != year);
                        candidate.approved |= approved && !ambiguous;
                        if automatic && !ambiguous {
                            candidate.conflict |=
                                *candidate.automatic_year.get_or_insert(year) != year;
                        }
                    }
                };
                consider(&name);
                // Another provider may have translated the same local name.
                // Its original spelling can veto an approval, never grant one.
                if consistent && original != name {
                    consider(&original);
                }
            },
        );
        let mut rejected = HashSet::new();
        for (row, dir, name, mut year) in pending {
            let Some(folder) = folders.get(dir) else {
                continue;
            };
            // A named show folder can supply a missing date. A dated
            // collection containing unrelated titles cannot.
            if let Some(folder_year) = folder.year
                && folder.title == name
            {
                if year != 0 && year != folder_year {
                    continue;
                }
                year = folder_year;
            }
            let mut lookup = (dir, name, (year != 0).then_some(year));
            if let Some(Candidate {
                group: Some(group),
                approved,
                automatic_year,
                conflict: false,
            }) = choices.get(&lookup)
                && let Some(local) = row.series_group_key()
            {
                if !*approved {
                    let Some(start) = automatic_year else {
                        continue;
                    };
                    // The local key can represent several files. A stale or
                    // contradictory position must veto the whole association.
                    let path = Path::new(row.file_path());
                    let parsed = parser::parse_video_path(path, Some(root));
                    let named =
                        |(season, number)| parser::may_name(path, Some(root), season, number);
                    if shelf::search_key(parsed.title.trim()) != lookup.1
                        || !row.episode_numbers().is_some_and(named)
                        || parsed
                            .year
                            .as_deref()
                            .is_some_and(|y| shelf::year_number(y) != *start)
                    {
                        rejected.insert(local);
                        continue;
                    }
                }
                lookup.2 = Some(0);
                if year != 0
                    && choices
                        .get(&lookup)
                        .is_some_and(|rival| rival.conflict || rival.group.as_ref() != Some(group))
                {
                    continue;
                }
                self.local.insert(local, group.clone());
            }
        }
        for local in rejected {
            self.local.remove(&local);
        }
    }

    pub fn resolve<'a>(&'a self, key: &'a str) -> &'a str {
        self.providers.get(key).map(String::as_str).unwrap_or(key)
    }

    pub fn display_group<'a>(&'a self, key: &'a str) -> &'a str {
        self.local
            .get(key)
            .or_else(|| self.by_year.get(key))
            .map(String::as_str)
            .unwrap_or_else(|| self.resolve(key))
    }

    /// These pairs exclude links to a provider, even when a local episode
    /// and an identified episode currently appear under the same cover.
    pub(crate) fn local_year_pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.by_year.iter().map(|(a, b)| (a.as_str(), b.as_str()))
    }

    /// Only confirmed aliases can participate in automatic metadata writes.
    pub fn identity_key(&self, record: &AxonCatalogRecord) -> Option<String> {
        let primary = record.series_group_key()?;
        Some(self.providers.get(&primary).cloned().unwrap_or(primary))
    }

    /// Consecutive episodes with one valid IMDb series ID share their
    /// provider identity. Resolve that identity once for the run. A local
    /// link can depend on an individual episode's eligibility, so always
    /// use the normal per-record lookup when such a link is present.
    pub(crate) fn visit_episode_runs<'a>(
        &self,
        mut rows: &[(&'a String, &'a AxonCatalogRecord)],
        mut accept: impl FnMut(String, &[(&'a String, &'a AxonCatalogRecord)]),
    ) {
        while let Some(&(_, first)) = rows.first() {
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id: id, ..
            } = first
                && crate::Core::imdb_data::valid_title_id(id)
                && let Some(primary) = self.identity_key(first)
                && !self.local.contains_key(&primary)
                && !self.by_year.contains_key(&primary)
            {
                let count = 1 + rows[1..].iter().take_while(|(_, row)| {
                    matches!(row, AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } if series_imdb_id == id)
                }).count();
                accept(primary, &rows[..count]);
                rows = &rows[count..];
            } else {
                if let Some(group) = self.key(first) {
                    accept(group, &rows[..1]);
                }
                rows = &rows[1..];
            }
        }
    }

    pub fn key(&self, record: &AxonCatalogRecord) -> Option<String> {
        let primary = self.identity_key(record)?;
        if let Some(group) = self
            .local
            .get(&primary)
            .or_else(|| self.by_year.get(&primary))
            && imdb_data::tv::eligible(record)
        {
            return Some(group.clone());
        }
        Some(primary)
    }
}

pub(crate) fn show_folder(file_path: &str) -> &Path {
    let dir = Path::new(file_path).parent().unwrap_or(Path::new(""));
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(parser::season_from_folder_name)
        .is_some()
    {
        dir.parent().unwrap_or(dir)
    } else {
        dir
    }
}
