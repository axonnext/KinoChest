//! TV alternatives for manual review require a real entry in each series’
//! episode listing. Never turn a series-only hit into an episode match.
use super::*;
use crate::Core::{
    lookup::same_season_title,
    models,
    omdb::{comparable_title, first_year_in, imdb_title_url},
    parallel,
    scores::{imdb_label, missing, missing_genre},
    shelf,
};

fn unidentified(row: &AxonCatalogRecord) -> bool {
    matches!(row, AxonCatalogRecord::TvSeriesEpisode {
        show_name, episode_number, series_imdb_id, series_imdb_url,
        episode_imdb_id, episode_imdb_url, manual_match: false, ..
    } if *episode_number > 0 && !missing(show_name) && show_name.chars().any(char::is_alphanumeric)
        && !row.has_match()
        && verified_identity(series_imdb_id, series_imdb_url) == Some(None)
        && verified_identity(episode_imdb_id, episode_imdb_url) == Some(None))
}

pub(crate) fn eligible(row: &AxonCatalogRecord) -> bool {
    requested_series(row).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Series {
    id: u64,
    title: String,
    original: Option<String>,
    years: String,
    genre: String,
}

// Distinct productions are review choices. An inconsistent record for
// the same ID, or overflow, must never select a winner by input order.
#[derive(Default)]
struct Choice {
    shows: std::collections::BTreeMap<u64, Series>,
    blocked: bool,
}

impl Choice {
    fn add(&mut self, show: &Series) {
        if self.blocked {
            return;
        }
        if let Some(prior) = self.shows.get(&show.id) {
            self.blocked = prior != show;
        } else if self.shows.len() >= 256 {
            self.blocked = true;
        } else {
            self.shows.insert(show.id, show.clone());
        }
    }
}

// Some providers append the production year to disambiguate remakes.
// Parse a separate, bracketed year only. A number within a name stays part
// of that name, and two conflicting local dates require manual review.
fn series_parts<'a>(name: &'a str, display: &str) -> Option<(&'a str, Option<u32>)> {
    let name = name.trim();
    let year = first_year_in(display);
    for (open, close) in [(" (", ')'), (" [", ']')] {
        if let Some((base, suffix)) = name.strip_suffix(close).and_then(|s| s.rsplit_once(open))
            && suffix.len() == 4
            && suffix.bytes().all(|c| c.is_ascii_digit())
            && let Some(stamp) = first_year_in(suffix)
            && base.chars().any(char::is_alphanumeric)
        {
            return year
                .is_none_or(|y| y == stamp)
                .then_some((base, Some(stamp)));
        }
    }
    Some((name, year))
}

fn requested_series(row: &AxonCatalogRecord) -> Option<(&str, Option<u32>)> {
    match row {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            ..
        } if unidentified(row) => series_parts(show_name, year_display),
        _ => None,
    }
}

#[derive(Default)]
struct Productions {
    exact: Choice,
    adjacent: Choice,
}
impl Productions {
    fn best(&self) -> impl Iterator<Item = (&Series, bool, bool)> {
        // Near-year matches still require one unique show. An exact tie
        // always requires a review choice, even if a listing is missing.
        let adjacent = self.exact.shows.is_empty() && !self.exact.blocked;
        let choices = if adjacent {
            &self.adjacent
        } else {
            &self.exact
        };
        let alternative = choices.shows.len() > 1;
        let valid = !choices.blocked && !(adjacent && alternative);
        choices
            .shows
            .values()
            .filter(move |_| valid)
            .map(move |show| (show, adjacent, alternative))
    }
}

#[derive(Default)]
pub(super) struct Requests {
    wanted: HashMap<String, HashMap<Option<u32>, Productions>>,
}

impl Requests {
    pub(super) fn new(catalog: &AxonDirectoryCatalog) -> Self {
        let mut req = Self::default();
        parallel::select(
            catalog.entries.values(),
            256,
            |row| requested_series(row).map(|(name, year)| (comparable_title(name), year)),
            |(name, year)| {
                req.wanted.entry(name).or_default().entry(year).or_default();
            },
        );
        req
    }

    pub(super) fn is_empty(&self) -> bool {
        self.wanted.is_empty()
    }

    pub(super) fn observe(&mut self, title: &super::missing::Title<'_>) {
        if !matches!(title.kind, b"tvSeries" | b"tvMiniSeries") {
            return;
        }
        let (id, name, original, year, end, genre) = (
            title.id,
            title.name,
            title.original,
            title.year,
            title.end,
            title.genre,
        );
        for alias in std::iter::once(&title.primary).chain(title.alias.as_ref()) {
            let Some(slots) = self.wanted.get_mut(alias) else {
                continue;
            };
            let Some(year) = year else {
                // An undated listing is not an exact year match. It rules out
                // uniqueness if the library supplies no year either.
                if let Some(slot) = slots.get_mut(&None) {
                    slot.exact.blocked = true;
                }
                continue;
            };
            let show = Series {
                id,
                title: name.to_owned(),
                original: original.map(str::to_owned),
                years: match plain_number(end).filter(|n| *n > year && *n <= 9999) {
                    Some(last) => format!("{year} - {last}"),
                    None => year.to_string(),
                },
                genre: std::str::from_utf8(genre)
                    .unwrap_or_default()
                    .split(',')
                    .filter(|g| *g != r"\N" && !missing(g))
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            for requested in [None, Some(year)] {
                if let Some(slot) = slots.get_mut(&requested) {
                    slot.exact.add(&show);
                }
            }
            // Premiere years can differ between providers. Require a named,
            // matching episode as independent evidence before using this.
            for adjacent in [year - 1, year + 1] {
                if let Some(slot) = slots.get_mut(&Some(adjacent)) {
                    slot.adjacent.add(&show);
                }
            }
        }
    }

    pub(super) fn series_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.wanted
            .values()
            .flat_map(|years| years.values())
            .flat_map(Productions::best)
            .map(|(show, _, _)| show.id)
    }

    pub(super) fn positions<'a>(
        &'a self,
        catalog: &'a AxonDirectoryCatalog,
        listings: &Listings,
    ) -> Vec<Position<'a>> {
        // A partial approval replaces the local series name with IMDb's
        // primary title. The next search may request only its original
        // title. Recognise approved siblings by the exact saved production
        // and still verify their episode IDs against the current listing.
        // The former primary title can now be the original title. Check
        // both names with the same case and Unicode rules, keeping
        // punctuation and the start year.
        if self.is_empty() {
            return Vec::new();
        }
        let approved: HashMap<_, _> = self
            .wanted
            .values()
            .flat_map(|years| years.values())
            .flat_map(Productions::best)
            .filter(|(_, adjacent, alternative)| !adjacent && !alternative)
            .flat_map(|(show, _, _)| {
                [Some(show.title.as_str()), show.original.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(move |name| (show, name))
            })
            .filter_map(|(show, name)| {
                Some((
                    (
                        shelf::search_key(name.trim()),
                        first_year_in(&show.years)?,
                        show.id,
                    ),
                    show,
                ))
            })
            .collect();
        let mut positions = Vec::new();
        parallel::select(
            catalog.entries.iter(),
            128,
            |(key, row)| {
                let AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    year_display,
                    series_imdb_id,
                    series_imdb_url,
                    season_number,
                    episode_number,
                    episode_name,
                    ..
                } = row
                else {
                    return None;
                };
                let (base, year) = series_parts(show_name, year_display)?;
                let unmatched = unidentified(row);
                let saved = if unmatched {
                    None
                } else {
                    let parent = verified_identity(series_imdb_id, series_imdb_url).flatten()?;
                    year.and_then(|y| {
                        // A provider may append the matching year to a translated
                        // title. Keep a literal IMDb title with that suffix valid too.
                        let exact =
                            |name: &str| approved.get(&(shelf::search_key(name.trim()), y, parent));
                        exact(show_name).or_else(|| {
                            if base != show_name.trim() {
                                exact(base)
                            } else {
                                None
                            }
                        })
                    })
                    .map(|&show| (show, false, false))
                };
                let candidates = saved
                    .is_none()
                    .then(|| self.wanted.get(&comparable_title(base))?.get(&year))
                    .flatten()
                    .into_iter()
                    .flat_map(Productions::best);
                let mut matches = saved.into_iter().chain(candidates).filter_map(
                    |(show, adjacent, alternative)| {
                        let listing = listings.get(&show.id)?;
                        let (season, number, id) =
                            listed_entry(listing, *season_number, *episode_number).ok()??;
                        // Previously approved siblings may corroborate a spelling
                        // difference on a later search, but are never proposed again.
                        if show.id == id || (!unmatched && !verified_pair(row, show.id, id)) {
                            return None;
                        }
                        Some((show, adjacent, alternative, id, (season, number)))
                    },
                );
                // One local file can have several possible productions. Parse its
                // filename only after a listing agrees, and only once for all of them.
                let (show, adjacent, alternative, id, listed) = matches.next()?;
                let label = super::missing::local_episode_title(row);
                // A placeholder already used the filename as its label if
                // available. Only a saved name can have independent evidence.
                let filename =
                    if super::missing::placeholder(episode_name, *season_number, *episode_number) {
                        None
                    } else {
                        crate::Core::lookup::rating_filename_title(row)
                    };
                let first = Position {
                    unmatched,
                    key,
                    row,
                    show,
                    id,
                    listed,
                    known_year: year.is_some(),
                    adjacent,
                    alternative,
                    named: !missing(&label) && same_season_title(&label, &label),
                    label,
                    filename: filename.map(Arc::from),
                };
                // The common single match needs no per-file vector allocation.
                let others = matches
                    .map(|(show, adjacent, alternative, id, listed)| Position {
                        show,
                        adjacent,
                        alternative,
                        id,
                        listed,
                        label: first.label.clone(),
                        filename: first.filename.clone(),
                        ..first
                    })
                    .collect::<Vec<_>>();
                Some((first, others))
            },
            |(first, others)| {
                positions.push(first);
                positions.extend(others);
            },
        );
        positions
    }
}

pub(super) struct Position<'a> {
    unmatched: bool,
    key: &'a str,
    row: &'a AxonCatalogRecord,
    label: Cow<'a, str>,
    filename: Option<Arc<str>>,
    named: bool,
    show: &'a Series,
    pub id: u64,
    listed: (u32, u32),
    known_year: bool,
    adjacent: bool,
    alternative: bool,
}
type Group = (u64, Option<u32>);

fn verified_pair(row: &AxonCatalogRecord, series: u64, episode: u64) -> bool {
    let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        episode_imdb_id,
        episode_imdb_url,
        ..
    } = row
    else {
        return false;
    };
    verified_identity(series_imdb_id, series_imdb_url) == Some(Some(series))
        && verified_identity(episode_imdb_id, episode_imdb_url) == Some(Some(episode))
}

impl Position<'_> {
    fn group(&self) -> Group {
        (
            self.show.id,
            self.row.episode_numbers().expect("TV position").0,
        )
    }

    fn local(&self) -> &str {
        &self.label
    }
}

// A show may have files using both season and absolute numbering. Visit
// the listing once and include specials only when season zero was requested.
fn visit_groups(
    requested: &HashMap<u64, HashSet<Option<u32>>>,
    listings: &Listings,
    mut visit: impl FnMut(Group, u64),
) {
    for (&show, seasons) in requested {
        let Some(listing) = listings.get(&show) else {
            continue;
        };
        let absolute = seasons.contains(&None);
        for &(season, _, id) in &listing.rows {
            if absolute && season > 0 {
                visit((show, None), id);
            }
            if seasons.contains(&Some(season)) {
                visit((show, Some(season)), id);
            }
        }
    }
}

// Even one named file can contradict a numbered placeholder if its title
// belongs to another episode we do not own. Reuse the same titles pass for
// all candidates in a season, including spelling checks and their witnesses.
pub(super) fn requested_titles(positions: &[Position<'_>], listings: &Listings) -> HashSet<u64> {
    let mut needed = HashSet::new();
    let mut groups = HashMap::<_, HashSet<_>>::new();
    for pos in positions.iter().filter(|p| p.unmatched) {
        needed.insert(pos.id);
        // Adjacent years already require an exact name at this position.
        if !pos.adjacent && pos.named {
            let (show, season) = pos.group();
            groups.entry(show).or_default().insert(season);
        }
    }
    visit_groups(&groups, listings, |_, id| {
        needed.insert(id);
    });
    needed
}

// A small spelling difference can be reviewed only when other, independent
// evidence confirms the numbering. One alphabetic word may differ, with the
// same stem and at most two letters changed at the end. Count Unicode
// characters, never bytes, and keep every numeric token significant.
pub(crate) fn similar_spelling(local: &str, provider: &str) -> bool {
    let a = comparable_title(local);
    let b = comparable_title(provider);
    let mut words = b.split_whitespace();
    let mut differs = false;
    for left in a.split_whitespace() {
        let Some(right) = words.next() else {
            return false;
        };
        if left == right {
            continue;
        }
        if differs || !left.chars().chain(right.chars()).all(char::is_alphabetic) {
            return false;
        }
        let prefix = left
            .chars()
            .zip(right.chars())
            .take_while(|(x, y)| x == y)
            .count();
        let n = left.chars().count();
        let m = right.chars().count();
        if prefix < 4 || n.min(m) < 5 || n.max(m) - prefix > 2 {
            return false;
        }
        differs = true;
    }
    differs && words.next().is_none()
}

#[derive(Debug, Clone)]
struct Witness {
    id: u64,
    key: String,
    before: AxonCatalogRecord,
    rating_update: Option<(String, u64)>,
}

impl Witness {
    fn still_matches(&self, catalog: &AxonDirectoryCatalog) -> bool {
        let Some(current) = catalog.entries.get(&self.key) else {
            return false;
        };
        if current == &self.before {
            return true;
        }
        // A combined search can save a supporting episode's missing score
        // before opening the review. Accept only that exact update. A new
        // identity, different title or changed file still invalidates it.
        let Some((score, taken)) = &self.rating_update else {
            return false;
        };
        let mut refreshed = self.before.clone();
        refreshed.set_title_imdb_rating(score);
        refreshed.set_imdb_rated_unix_secs(*taken);
        current == &refreshed
    }
}

// The first two independent witnesses in catalogue order suffice for
// every correction except those about a copy of one of these two episodes.
// Even for a long season there are at most three different pairs to find.
type Proof = Arc<[Witness; 2]>;

#[derive(Default)]
struct Witnesses<'a> {
    rows: Vec<&'a Position<'a>>,
    usual: std::sync::OnceLock<Option<Proof>>,
    without_first: std::sync::OnceLock<Option<Proof>>,
    without_second: std::sync::OnceLock<Option<Proof>>,
}

impl Witnesses<'_> {
    fn pair(&self, exclude: Option<u64>) -> Option<Proof> {
        let mut matches = self.rows.iter().copied().filter(|p| Some(p.id) != exclude);
        let first = matches.next()?;
        let second =
            matches.find(|p| p.id != first.id && !same_season_title(first.local(), p.local()))?;
        Some(Arc::new([first, second].map(|p| Witness {
            id: p.id,
            key: p.key.into(),
            before: p.row.clone(),
            rating_update: None,
        })))
    }

    fn corroboration(&self, exclude: u64) -> Option<Proof> {
        // If no usual pair exists, excluding the first ID might still
        // change which title is compared with all the remaining ones.
        if self.rows.first()?.id == exclude {
            return self
                .without_first
                .get_or_init(|| self.pair(Some(exclude)))
                .clone();
        }
        let usual = self.usual.get_or_init(|| self.pair(None)).as_ref()?;
        if usual[1].id == exclude {
            self.without_second
                .get_or_init(|| self.pair(Some(exclude)))
                .clone()
        } else {
            Some(usual.clone())
        }
    }
}

struct Proposal<'a> {
    position: &'a Position<'a>,
    title: &'a str,
    confirmed: bool,
    spelling: bool,
}

fn proposal<'a>(
    p: &'a Position<'a>,
    primary: &'a str,
    original: &'a str,
    confirmed: bool,
) -> Option<Proposal<'a>> {
    let local = p.local();
    // Only an actual placeholder for this file permits matching by number.
    if !p.named {
        let (season, number) = p.row.episode_numbers()?;
        if !super::missing::placeholder(local, season, number) {
            return None;
        }
    }
    if p.adjacent && !confirmed {
        return None;
    }
    let listed = [primary, original]
        .into_iter()
        .find(|s| same_season_title(s, s));
    let spelling = p.named && listed.is_some() && !confirmed;
    let title = if spelling {
        if !p.known_year || p.alternative {
            return None;
        }
        [primary, original]
            .into_iter()
            .find(|name| similar_spelling(local, name))?
    } else if let Some(name) = listed {
        name
    } else {
        let (season, number) = p.listed;
        if [primary, original]
            .into_iter()
            .any(|s| !super::missing::placeholder(s, Some(season), number))
        {
            return None;
        }
        if p.named {
            local
        } else if !primary.is_empty() {
            primary
        } else {
            original
        }
    };
    (!title.chars().any(char::is_control)).then_some(Proposal {
        position: p,
        title,
        confirmed,
        spelling,
    })
}

// Only a possible spelling correction or a numbered provider placeholder
// needs a search for competing names. Index those seasons once, including
// episodes the library does not own. A missing alias pair blocks the group.
#[derive(Default)]
struct CompetingTitles<'a> {
    checked: bool,
    incomplete: bool,
    names: HashMap<[char; 4], Vec<(u64, &'a str)>>,
}

// An exact match shares the normalised title or its part-free stem. A
// spelling match keeps at least four leading letters of the changed word.
// Use both prefixes to narrow the search, then apply the full rules.
fn prefixes(name: &str) -> impl Iterator<Item = [char; 4]> {
    let prefix = |text: &str| {
        let mut key = ['\0'; 4];
        for (place, ch) in key.iter_mut().zip(comparable_title(text).chars()) {
            *place = ch;
        }
        key
    };
    let full = prefix(name);
    let (stem, part) = crate::Core::lookup::episode_parts(name);
    let other = part.map(|_| prefix(stem)).filter(|value| *value != full);
    std::iter::once(full).chain(other)
}

impl<'a> CompetingTitles<'a> {
    fn request(&mut self, local: &str) {
        for prefix in prefixes(local) {
            self.names.entry(prefix).or_default();
        }
    }

    fn record(&mut self, id: u64, titles: &'a super::missing::Titles) {
        self.checked = true;
        if self.incomplete {
            return;
        }
        let Some(Some((a, b))) = titles.get(&id) else {
            self.incomplete = true;
            self.names.clear();
            return;
        };
        for name in std::iter::once(a).chain((b != a).then_some(b)) {
            for prefix in prefixes(name) {
                // A single local file can need an entire series listing.
                // Keep only aliases which could veto one of our candidates.
                if let Some(names) = self.names.get_mut(&prefix) {
                    names.push((id, name));
                }
            }
        }
    }

    fn unique(&self, id: u64, local: &str, spelling: bool) -> bool {
        self.checked
            && !self.incomplete
            && !prefixes(local)
                .filter_map(|prefix| self.names.get(&prefix))
                .flatten()
                .any(|&(other, name)| {
                    other != id
                        && (same_season_title(local, name)
                            || (spelling && similar_spelling(local, name)))
                })
    }
}

pub(super) fn suggestions(
    positions: Vec<Position<'_>>,
    listings: &Listings,
    titles: &super::missing::Titles,
) -> Vec<Suggestion> {
    let mut witnesses = HashMap::<Group, Witnesses<'_>>::new();
    let mut proposals = Vec::new();
    let mut groups = HashMap::<_, HashSet<_>>::new();
    let mut competing = HashMap::<Group, CompetingTitles<'_>>::new();
    // Approved siblings and new candidates must pass the same checks.
    // A witness in the last window can support a file in the first one.
    parallel::select(
        positions.iter(),
        64,
        |p| {
            let (primary, original) = titles.get(&p.id)?.as_ref()?;
            let (season, number) = p.listed;
            if !super::missing::titles_fit_position(primary, original, season, number) {
                return None;
            }
            let confirmed = p.named
                && (same_season_title(p.local(), primary)
                    || same_season_title(p.local(), original));
            let witness = confirmed && p.known_year && !p.adjacent && !p.alternative;
            if !witness && !p.unmatched {
                return None;
            }
            if !super::missing::filename_agrees(p.filename.as_deref(), p.local(), primary, original)
            {
                return None;
            }
            let proposed = if p.unmatched {
                proposal(p, primary, original, confirmed)
            } else {
                None
            };
            Some((p, witness, proposed))
        },
        |(p, witness, proposed)| {
            if witness {
                witnesses.entry(p.group()).or_default().rows.push(p);
            }
            if let Some(pick) = proposed {
                if p.named && !pick.confirmed {
                    let (show, season) = p.group();
                    groups.entry(show).or_default().insert(season);
                    competing
                        .entry((show, season))
                        .or_default()
                        .request(p.local());
                }
                proposals.push(pick);
            }
        },
    );
    visit_groups(&groups, listings, |group, id| {
        competing.entry(group).or_default().record(id, titles);
    });
    let mut result = Vec::new();
    parallel::select(
        proposals.iter(),
        64,
        |pick| {
            let p = pick.position;
            let support = if pick.spelling {
                Some(witnesses.get(&p.group())?.corroboration(p.id)?)
            } else {
                None
            };
            if p.named
                && !pick.confirmed
                && !competing
                    .get(&p.group())?
                    .unique(p.id, p.local(), pick.spelling)
            {
                return None;
            }
            Some(Suggestion {
                key: p.key.to_owned(),
                before: p.row.clone(),
                show: p.show.clone(),
                id: p.id,
                title: pick.title.to_owned(),
                known_year: p.known_year,
                named: pick.confirmed,
                adjacent: p.adjacent,
                alternative: p.alternative,
                support,
                series_score: None,
                episode_score: None,
            })
        },
        |pick| result.push(pick),
    );
    result
}

#[derive(Debug, Clone)]
pub(crate) struct Suggestion {
    pub key: String,
    pub before: AxonCatalogRecord,
    show: Series,
    pub(super) id: u64,
    title: String,
    known_year: bool,
    adjacent: bool,
    alternative: bool,
    named: bool,
    support: Option<Proof>,
    series_score: Option<String>,
    episode_score: Option<String>,
}
impl Suggestion {
    pub(crate) fn is_alternative(&self) -> bool {
        self.alternative
    }

    // Opening a previously matched series can update the supporting
    // episodes during download. Take those series details once, before
    // review. The episode evidence and subsequent approval stay strict.
    pub(crate) fn prepare_series_details(&mut self, catalog: &AxonDirectoryCatalog) {
        if let Some(support) = &mut self.support {
            for row in Arc::make_mut(support) {
                if verified_pair(&row.before, self.show.id, row.id)
                    && let Some(current) = catalog.entries.get(&row.key)
                {
                    super::missing::copy_series_details(&mut row.before, current);
                }
            }
        }
    }

    // A spelling suggestion also depends on the other episodes whose
    // titles corroborate its position. Keep their snapshots in step.
    pub(crate) fn prepare_review_sources(
        &mut self,
        mut prepare: impl FnMut(&str, &mut AxonCatalogRecord),
    ) {
        prepare(&self.key, &mut self.before);
        if let Some(support) = &mut self.support {
            for row in Arc::make_mut(support) {
                prepare(&row.key, &mut row.before);
            }
        }
    }

    pub(crate) fn position(&self) -> (Option<u32>, u32) {
        self.before.episode_numbers().expect("TV suggestion")
    }

    pub(crate) fn review_order(&self) -> (&str, &str, u64, (u8, u32, u32), &str) {
        let (season, number) = self.position();
        (
            &self.show.title,
            &self.show.years,
            self.show.id,
            shelf::episode_order(season, number),
            &self.key,
        )
    }

    pub(super) fn witness_ids(&self) -> impl Iterator<Item = (u64, u64, Option<u32>, u32)> + '_ {
        self.support.iter().flat_map(|rows| rows.iter()).map(|row| {
            let (season, number) = row.before.episode_numbers().expect("TV evidence");
            (self.show.id, row.id, season, number)
        })
    }
    pub fn files(&self) -> impl Iterator<Item = (&str, &models::FileFingerprint)> {
        std::iter::once((self.key.as_str(), self.before.fingerprint())).chain(
            self.support
                .iter()
                .flat_map(|rows| rows.iter())
                .map(|r| (r.key.as_str(), r.before.fingerprint())),
        )
    }
    /// Review searches the actual names independently of the displayed position.
    pub(crate) fn review_titles(&self) -> (&str, &str, &str) {
        // A provider may supply "Episode #1.2" even for an absolute-numbered
        // file. Keep that label for display only, using the same title rule
        // that distinguished a named episode from a placeholder above.
        let episode = models::episode_title(&self.title)
            .filter(|title| same_season_title(title, title))
            .unwrap_or_default();
        (&self.show.title, &self.show.years, episode)
    }
    pub fn title(&self) -> String {
        let (season, number) = self.position();
        let position = models::episode_position(season, number);
        format!(
            "{} ({}) · {position} · {}",
            self.show.title, self.show.years, self.title
        )
    }
    pub fn page(&self) -> String {
        imdb_title_url(&title_id(self.id))
    }
    pub fn detail(&self) -> String {
        format!(
            "{}   ·   Episode {}   ·   Series {} ({})",
            title_id(self.id),
            self.episode_score.as_deref().unwrap_or("unrated"),
            self.series_score.as_deref().unwrap_or("unrated"),
            title_id(self.show.id)
        )
    }
    pub fn reason(&self) -> String {
        if self.support.is_some() {
            return "Check spelling · two other episodes agree".into();
        }
        let series = if self.alternative {
            "Possible match · check series"
        } else if self.adjacent {
            "Check year (differs by one)"
        } else if self.known_year {
            "Series and year"
        } else {
            "Unique series"
        };
        let episode = if self.named {
            "episode number and title"
        } else {
            "episode number"
        };
        format!("{series}, {episode}")
    }

    pub fn accepted(&self, catalog: &AxonDirectoryCatalog, now: u64) -> Option<AxonCatalogRecord> {
        let current = catalog.entries.get(&self.key)?;
        if current != &self.before
            || !eligible(current)
            || self
                .support
                .as_ref()
                .is_some_and(|rows| rows.iter().any(|r| !r.still_matches(catalog)))
        {
            return None;
        }
        let mut updated = current.clone();
        let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            series_imdb_id,
            series_imdb_url,
            episode_name,
            episode_imdb_id,
            episode_imdb_url,
            series_imdb_rating,
            manual_match,
            details,
            last_lookup_unix_secs,
            imdb_listed_unix_secs,
            imdb_rated_unix_secs,
            omdb_pending,
            ..
        } = &mut updated
        else {
            return None;
        };
        *show_name = self.show.title.clone();
        *year_display = self.show.years.clone();
        *series_imdb_id = title_id(self.show.id);
        *series_imdb_url = imdb_title_url(series_imdb_id);
        *episode_name = self.title.clone();
        *episode_imdb_id = title_id(self.id);
        *episode_imdb_url = self.page();
        *manual_match = true;
        *omdb_pending = false;
        *last_lookup_unix_secs = now;
        *imdb_listed_unix_secs = now;
        if missing_genre(&details.genre) {
            details.genre = self.show.genre.clone();
        }
        if imdb_label(series_imdb_rating).is_empty()
            && let Some(rating) = &self.series_score
        {
            *series_imdb_rating = rating.clone();
        }
        if imdb_label(&details.imdb_rating).is_empty()
            && let Some(rating) = &self.episode_score
        {
            details.imdb_rating = rating.clone();
            *imdb_rated_unix_secs = now;
        }
        Some(updated)
    }
}
pub(super) fn attach_ratings(
    suggestions: &mut [Suggestion],
    ratings: &Ratings,
    episodes: &MissingRatings,
) {
    let updates = suggestions
        .iter()
        .any(|pick| pick.support.is_some())
        .then(|| episodes.score_updates());
    parallel::for_each_mut(suggestions, 128, |pick| {
        pick.series_score = ratings.by_number(pick.show.id);
        pick.episode_score = ratings.by_number(pick.id);
        if let (Some(updates), Some(rows)) = (&updates, &mut pick.support) {
            for row in Arc::make_mut(rows) {
                if verified_pair(&row.before, pick.show.id, row.id)
                    && imdb_label(&row.before.details().imdb_rating).is_empty()
                {
                    row.rating_update = updates
                        .get(row.key.as_str())
                        .filter(|(id, _)| title_number(id.as_bytes()) == Some(row.id))
                        .map(|(_, score)| ((*score).to_owned(), ratings.taken()));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{omdb, parser};

    #[test]
    fn spelling_uses_whole_letters_and_keeps_part_numbers_significant() {
        assert!(similar_spelling("Northern Harbour", "Northern Harbor"));
        assert!(similar_spelling("Caféterie", "Caféteria"));
        for (a, b) in [
            ("Winter Garden", "Winters Gardens"),
            ("Star", "Stars"),
            ("Part 12", "Part 13"),
            ("Blue Sky", "Blue Skies"),
            ("Five Boats", "Five Boats II"),
            ("Spring", "Spring"),
            ("Candle 2", "Candle 3"),
            ("Moonlight", "Moonrise"),
        ] {
            assert!(!similar_spelling(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn competing_titles_preserve_aliases_parts_and_unicode_spelling_rules() {
        let names = [
            ("The Bay (01)", "Die Straße"),
            ("Caféterie", "北"),
            ("A Light (1)", "An Island"),
            ("The (2)", "Owls"),
            ("Harbour Lights", "Northern Harbour"),
            ("Ö (3)", "Été & Mer"),
            ("Episode #1.7", ""),
        ];
        let titles: super::missing::Titles = names
            .iter()
            .enumerate()
            .map(|(i, &(a, b))| (i as u64, Some((a.into(), b.into()))))
            .collect();
        let locals = [
            "Bay",
            "Bay (1)",
            "Bay (2)",
            "DIE STRASSE",
            "Caféteria",
            "北 (2)",
            "Light",
            "The",
            "An Island",
            "The Harbor Lights",
            "Northern Harbor",
            "ö",
            "ÉTÉ AND MER",
            "Episode 7",
            "Different",
        ];
        let mut index = CompetingTitles::default();
        for local in locals {
            index.request(local);
        }
        for &id in titles.keys() {
            index.record(id, &titles);
        }
        for local in locals {
            for exclude in [0, 1, 4, 99] {
                for spelling in [false, true] {
                    let conflict = names.iter().enumerate().any(|(i, &(a, b))| {
                        i as u64 != exclude
                            && [a, b].iter().any(|name| {
                                same_season_title(local, name)
                                    || (spelling && similar_spelling(local, name))
                            })
                    });
                    assert_eq!(
                        index.unique(exclude, local, spelling),
                        !conflict,
                        "{local} / {exclude} / {spelling}"
                    );
                }
            }
        }
        index.record(100, &titles);
        assert!(!index.unique(99, "Different", false));
    }

    #[test]
    fn tv_title_groups_include_unowned_episodes_and_keep_specials_separate() {
        let listings = Listings::from([(
            11,
            SeriesListing {
                rows: vec![(0, 1, 91), (1, 1, 92), (1, 2, 93), (2, 1, 94), (3, 1, 95)],
                ..Default::default()
            },
        )]);
        let mut found = BTreeMap::<_, Vec<_>>::new();
        let groups = HashMap::from([(11, HashSet::from([None, Some(0), Some(2)]))]);
        visit_groups(&groups, &listings, |(show, season), id| {
            assert_eq!(show, 11);
            found.entry(season).or_default().push(id);
        });
        assert_eq!(
            found,
            BTreeMap::from([
                (None, vec![92, 93, 94, 95]),
                (Some(0), vec![91]),
                (Some(2), vec![94])
            ])
        );
    }

    #[test]
    fn tv_alternatives_share_filename_evidence_and_stop_at_the_production_limit() {
        let mut catalog = AxonDirectoryCatalog::default();
        let path = Path::new("Fern.S01E02.Very.Long.Winter.Night.mkv");
        let parsed = parser::ParsedMediaFilename {
            title: "Fern".into(),
            year: Some("2022".into()),
            season: Some(1),
            episode: Some(2),
            episode_title: Some("Very Long Winter Night".into()),
        };
        let row =
            omdb::unmatched_record(&parsed, omdb::FileFacts::new(path, Default::default()), 0);
        assert!(crate::Core::lookup::rating_filename_title(&row).is_some());
        catalog.entries.insert("a".into(), row);
        let mut requests = Requests::new(&catalog);
        let show = |id| super::missing::Title {
            id,
            kind: b"tvSeries",
            name: "Fern",
            original: None,
            primary: "fern".into(),
            alias: None,
            year: Some(2022),
            end: b"",
            runtime: b"",
            genre: b"Drama",
        };
        let mut listings = Listings::new();
        for id in 1..=256 {
            requests.observe(&show(id));
            listings.insert(
                id,
                SeriesListing {
                    rows: vec![(1, 1, 1000 + id), (1, 2, 2000 + id)],
                    ..Default::default()
                },
            );
        }
        let positions = requests.positions(&catalog, &listings);
        assert_eq!(positions.len(), 256);
        let first = positions[0].filename.as_ref().unwrap();
        assert!(
            positions
                .iter()
                .all(|p| p.alternative && Arc::ptr_eq(p.filename.as_ref().unwrap(), first))
        );
        drop(positions);
        requests.observe(&show(257));
        assert!(requests.positions(&catalog, &listings).is_empty());
    }

    #[test]
    fn late_approved_witnesses_support_early_proposals_across_tv_windows() {
        crate::Core::resources::worker_limit();
        let episode = |number: u32, label: &str, approved: bool| {
            let parsed = parser::ParsedMediaFilename {
                title: "Fern".into(),
                year: Some("2022".into()),
                season: Some(1),
                episode: Some(number),
                episode_title: Some(label.into()),
            };
            let name = format!("Fern.S01E{number:02}.mkv");
            let mut row = omdb::unmatched_record(
                &parsed,
                omdb::FileFacts::new(Path::new(&name), Default::default()),
                0,
            );
            if approved
                && let AxonCatalogRecord::TvSeriesEpisode {
                    series_imdb_id,
                    episode_imdb_id,
                    ..
                } = &mut row
            {
                *series_imdb_id = title_id(80);
                *episode_imdb_id = title_id(80 + u64::from(number));
            }
            row
        };
        let mut catalog = AxonDirectoryCatalog::default();
        catalog
            .entries
            .insert("a".into(), episode(1, "Harbor", false));
        let blank = episode(4, "Episode 4", false);
        for n in 0..parallel::ROW_BATCH + 7 {
            catalog.entries.insert(format!("b{n:05}"), blank.clone());
        }
        catalog
            .entries
            .insert("z1".into(), episode(2, "Birch", true));
        catalog
            .entries
            .insert("z2".into(), episode(3, "Driftwood", true));
        let mut requests = Requests::new(&catalog);
        requests.observe(&super::missing::Title {
            id: 80,
            kind: b"tvSeries",
            name: "Fern",
            original: None,
            primary: "fern".into(),
            alias: None,
            year: Some(2022),
            end: b"",
            runtime: b"",
            genre: b"Drama",
        });
        let listings = Listings::from([(
            80,
            SeriesListing {
                rows: vec![
                    (1, 1, 81),
                    (1, 2, 82),
                    (1, 3, 83),
                    (1, 4, 84),
                    (1, 5, 85),
                    (2, 1, 86),
                    (0, 1, 87),
                ],
                ..Default::default()
            },
        )]);
        let titles: super::missing::Titles = [
            (81, "Harbour"),
            (82, "Birch"),
            (83, "Driftwood"),
            (84, "Trail"),
            (85, "Storm"),
        ]
        .into_iter()
        .map(|(id, name)| (id, Some((name.into(), name.into()))))
        .collect();
        let positions = requests.positions(&catalog, &listings);
        assert_eq!(positions.len(), catalog.entries.len());
        assert_eq!(
            requested_titles(&positions, &listings),
            HashSet::from([81, 82, 83, 84, 85])
        );
        let mut picks = suggestions(positions, &listings, &titles);
        assert!(
            picks
                .iter()
                .map(|s| &s.key)
                .eq(catalog.entries.keys().take(catalog.entries.len() - 2))
        );
        assert_eq!(
            picks[0].files().map(|(key, _)| key).collect::<Vec<_>>(),
            ["a", "z1", "z2"]
        );
        let scores = Ratings::read(
            &b"tconst\taverageRating\tnumVotes\ntt0000080\t8.7\t2\ntt0000081\t7.3\t1\ntt0000084\t6.2\t5\n"
                [..],
            45,
        )
        .unwrap();
        attach_ratings(&mut picks, &scores, &MissingRatings::default());
        assert_eq!(picks[0].episode_score.as_deref(), Some("7.3"));
        assert!(
            picks[1..]
                .iter()
                .all(|s| s.series_score.as_deref() == Some("8.7")
                    && s.episode_score.as_deref() == Some("6.2"))
        );
        assert!(picks[0].accepted(&catalog, 46).is_some());
        catalog.entries.remove("z2");
        assert!(picks[0].accepted(&catalog, 46).is_none());
    }

    #[test]
    fn cached_tv_witness_pairs_never_count_a_copy_of_the_target() {
        let path = Path::new("Fern.S01E01.mkv");
        let row = omdb::unmatched_record(
            &parser::parse_video_path(path, None),
            omdb::FileFacts::new(path, Default::default()),
            0,
        );
        let show = Series {
            id: 20,
            title: "Fern".into(),
            original: None,
            years: "2022".into(),
            genre: String::new(),
        };
        let positions = [
            (1, "River"),
            (1, "River"),
            (2, "River (1)"),
            (3, "River (2)"),
            (4, "Town"),
        ]
        .map(|(id, name)| Position {
            unmatched: true,
            key: name,
            row: &row,
            label: Cow::Borrowed(name),
            filename: None,
            named: true,
            show: &show,
            id,
            listed: (1, id as u32),
            known_year: true,
            adjacent: false,
            alternative: false,
        });
        for count in [4, 5] {
            let witnesses = Witnesses {
                rows: positions[..count].iter().collect(),
                ..Default::default()
            };
            let proof = |exclude| {
                witnesses
                    .corroboration(exclude)
                    .map(|pair| [pair[0].id, pair[1].id])
            };
            // An unnumbered "River" can agree with either numbered part,
            // but the two different parts remain independent of one another.
            assert_eq!(proof(5), (count == 5).then_some([1, 4]));
            assert_eq!(proof(1), Some([2, 3]));
            assert_eq!(proof(4), None);
            assert_eq!(proof(3), (count == 5).then_some([1, 4]));
            assert_eq!(proof(1), Some([2, 3]));
        }
    }
}
