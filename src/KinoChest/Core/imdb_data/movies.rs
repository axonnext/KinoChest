//! Suggestions only. No row changes until the user chooses it in the review.
//! Keep the matching index proportional to the library, never to the full IMDb file.
use super::*;
use crate::Core::{
    omdb::{comparable_title, imdb_title_url, sequel_number},
    parallel, release_name,
    scores::{missing, missing_genre},
};

pub(crate) fn eligible(record: &AxonCatalogRecord) -> bool {
    matches!(record, AxonCatalogRecord::Movie { title, imdb_id, imdb_url, tmdb_id, manual_match: false, .. }
        if !missing(title) && title.chars().any(char::is_alphanumeric)
            && missing(imdb_id) && missing(imdb_url) && missing(tmdb_id))
}

// A saved page may be the only identifier in a catalogue record. A malformed
// field or conflicting page must not identify other films by association.
fn anchor(record: &AxonCatalogRecord) -> Option<String> {
    let AxonCatalogRecord::Movie {
        imdb_id, imdb_url, ..
    } = record
    else {
        return None;
    };
    verified_identity(imdb_id, imdb_url)?.map(title_id)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Film {
    name: String,
    year: u32,
    id: String,
    minutes: Option<u32>,
    genre: String,
    series: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Evidence {
    TitleYear,
    UniqueTitle,
    Alternative,
    Position(u32),
    Miniseries,
}

#[derive(Clone, Debug)]
pub(crate) struct Suggestion {
    pub key: String,
    pub before: AxonCatalogRecord,
    pub evidence: Evidence,
    film: Film,
    rating: Option<String>,
    // All suggestions supported by the same set share its original evidence.
    group: Option<Arc<Group>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Related {
    key: String,
    raw: String,
    imdb: Option<String>,
    eligible: bool,
    native: Option<u64>,
    title: Option<(String, Option<u32>)>,
    fingerprint: crate::Core::models::FileFingerprint,
}
impl Related {
    fn new(key: &str, r: &AxonCatalogRecord) -> Self {
        Self {
            key: key.to_owned(),
            raw: r.raw_filename().to_owned(),
            imdb: anchor(r),
            eligible: eligible(r),
            native: r.movie_tmdb_id(),
            title: movie_key(r),
            fingerprint: *r.fingerprint(),
        }
    }
    fn still_matches(&self, catalog: &AxonDirectoryCatalog) -> bool {
        catalog.entries.get(&self.key).is_some_and(|row| {
            row.fingerprint() == &self.fingerprint
                && row.raw_filename() == self.raw
                && row.movie_tmdb_id() == self.native
                && eligible(row) == self.eligible
                && anchor(row) == self.imdb
                && movie_key(row) == self.title
        })
    }
}

type PartKey = (String, String, u32);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum GroupKey {
    Numbered(SetKey),
    Multipart(PartKey),
}

#[derive(Debug)]
struct Group {
    key: GroupKey,
    members: Vec<Related>,
}

impl Group {
    fn new<T>(key: GroupKey, catalog: &AxonDirectoryCatalog, items: &[(T, String)]) -> Arc<Self> {
        let members = items
            .iter()
            .map(|(_, k)| Related::new(k, &catalog.entries[k]))
            .collect();
        Arc::new(Self { key, members })
    }

    fn current(&self, catalog: &AxonDirectoryCatalog) -> bool {
        self.members
            .iter()
            .all(|prior| prior.still_matches(catalog))
    }
}

struct GroupMatch<'a> {
    film: &'a Film,
    evidence: Evidence,
    group: Arc<Group>,
}

// Return borrowed matches from each worker. A name shared by many films
// must not produce a window full of cloned catalogue records.
enum Pick<'a> {
    Direct(&'a Film, Evidence),
    Group(&'a GroupMatch<'a>),
    Alternatives(Vec<&'a Film>),
}

/// Keep this cache local to one verification. The selected proposals
/// hold all groups alive for the duration of the pass.
#[derive(Default)]
pub(crate) struct VerifiedGroups {
    checked: HashMap<*const Group, bool>,
}

impl VerifiedGroups {
    pub(crate) fn unchanged(
        &mut self,
        movie: &Suggestion,
        mut check: impl FnMut((&str, &crate::Core::models::FileFingerprint)) -> bool,
    ) -> bool {
        if !check((&movie.key, movie.before.fingerprint())) {
            return false;
        }
        movie.group.as_ref().is_none_or(|group| {
            *self.checked.entry(Arc::as_ptr(group)).or_insert_with(|| {
                group
                    .members
                    .iter()
                    .all(|s| check((&s.key, &s.fingerprint)))
            })
        })
    }
}

impl Suggestion {
    pub fn title(&self) -> String {
        format!("{} ({})", self.film.name, self.film.year)
    }
    pub fn page(&self) -> String {
        imdb_title_url(&self.film.id)
    }
    pub fn detail(&self) -> String {
        let mut parts = vec![self.film.id.clone()];
        if let Some(m) = self.film.minutes
            && !self.film.series
        {
            parts.push(format!("{m} min"));
        }
        if let Some(r) = &self.rating {
            parts.push(format!("IMDb {r}"));
        }
        if !self.film.genre.is_empty() {
            parts.push(self.film.genre.clone());
        }
        parts.join("   ·   ")
    }

    #[cfg(test)]
    pub fn accepted(&self, catalog: &AxonDirectoryCatalog, now: u64) -> Option<AxonCatalogRecord> {
        if self
            .group
            .as_ref()
            .is_some_and(|group| !group.current(catalog))
        {
            return None;
        }
        self.accepted_for_review(catalog, now)
    }

    /// Prepare one row of a review batch. The caller must run
    /// retain_current_sets on the batch before displaying or applying it.
    pub(crate) fn accepted_for_review(
        &self,
        catalog: &AxonDirectoryCatalog,
        now: u64,
    ) -> Option<AxonCatalogRecord> {
        let live = catalog.entries.get(&self.key)?;
        if !eligible(live) || live != &self.before {
            return None;
        }
        let mut row = live.clone();
        let AxonCatalogRecord::Movie {
            title,
            year,
            imdb_id,
            imdb_url,
            manual_match,
            details,
            last_lookup_unix_secs,
            imdb_rated_unix_secs,
            scores_checked_unix_secs,
            collection_checked_unix_secs,
            ..
        } = &mut row
        else {
            return None;
        };
        *title = self.film.name.clone();
        *year = self.film.year.to_string();
        *imdb_id = self.film.id.clone();
        *imdb_url = self.page();
        *manual_match = true;
        *last_lookup_unix_secs = now;
        *scores_checked_unix_secs = 0;
        *collection_checked_unix_secs = 0;
        if missing_genre(&details.genre)
            || crate::Core::unsorted_providers::clean_genres(&details.genre).is_empty()
        {
            details.genre = self.film.genre.clone();
        }
        // A miniseries runtime is not the duration of an individual file.
        if !self.film.series
            && missing(&details.runtime)
            && let Some(m) = self.film.minutes
        {
            details.runtime = format!("{m} min");
        }
        if crate::Core::scores::imdb_label(&details.imdb_rating).is_empty()
            && let Some(score) = &self.rating
        {
            details.imdb_rating = score.clone();
            *imdb_rated_unix_secs = now;
        }
        Some(row)
    }
}

// Keep collisions ambiguous, even for extremely common one-word titles.
#[derive(Default)]
struct Choices {
    by_id: BTreeMap<String, Film>,
    uncertain: bool,
    undated: bool,
}
impl Choices {
    fn unique(&self, year: Option<u32>) -> Option<&Film> {
        if self.uncertain || (year.is_none() && self.undated) {
            return None;
        }
        let mut matches = self
            .by_id
            .values()
            .filter(|film| year.is_none_or(|y| y == film.year));
        let film = matches.next()?;
        matches.next().is_none().then_some(film)
    }

    fn add(&mut self, film: &Film) {
        if let Some(old) = self.by_id.get(&film.id) {
            self.uncertain |= old != film;
        } else if self.by_id.len() >= 256 {
            self.uncertain = true;
        } else {
            self.by_id.insert(film.id.clone(), film.clone());
        }
    }
}

type SetKey = (String, String);

// Without a verified local anchor, require a substantial shared title and
// actual subtitle boundaries in IMDb. Loose prefix matches are insufficient.
fn distinctive(base: &str) -> bool {
    base.split_whitespace().count() >= 3 && base.chars().filter(|c| c.is_alphabetic()).count() >= 12
}

fn numbered(key: &str, r: &AxonCatalogRecord) -> Option<(SetKey, u32)> {
    if r.episode_numbers().is_some() {
        return None;
    }
    let raw = r.raw_filename();
    let (stem, number) = release_name::numbered_name(raw).or_else(|| {
        // A year or a release tag can follow the number. Check the filename
        // itself so the group survives approval and a changed display title.
        static BEFORE_TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"[ ._-][0-9]{1,2}[ ._(-]").expect("number before tag")
        });
        if !BEFORE_TAG.is_match(raw) || split_part(raw).is_some() {
            return None;
        }
        let parsed = release_name::read_file(raw);
        let (base, n) = release_name::numbered_name(&parsed.title)?;
        distinctive(&comparable_title(&base)).then_some((base, n))
    })?;
    let stem = comparable_title(&stem);
    (!stem.is_empty() && number > 0).then(|| ((folder(key).to_owned(), stem), number))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Part {
    number: u32,
    total: Option<u32>,
}

// Keep invalid and inconsistent markers in the group as blockers. Dropping
// "Part 1 of 3" from consideration could leave a plausible but incomplete set.
fn split_part(file: &str) -> Option<Part> {
    static MARKER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:part|pt|cd|disc|disk)[^\p{L}\p{N}]*([0-9]+)(?:[^\p{L}\p{N}]*of[^\p{L}\p{N}]*([0-9]+))?\b")
            .expect("valid part marker")
    });
    let file = file.replace('_', " ");
    let mut part: Option<Part> = None;
    for caps in MARKER.captures_iter(&file) {
        let number = caps[1].parse().unwrap_or(0);
        let total = caps.get(2).map(|m| m.as_str().parse().unwrap_or(0));
        if let Some(old) = part {
            if old.number != number || matches!((old.total, total), (Some(a), Some(b)) if a != b) {
                return Some(Part {
                    number: 0,
                    total: None,
                });
            }
            part = Some(Part {
                number,
                total: total.or(old.total),
            });
        } else {
            part = Some(Part { number, total });
        }
    }
    part
}

#[derive(Default)]
struct Sequence {
    films: Choices,
    // Both primary and original titles can carry an explicit position.
    ordinals: HashMap<String, u32>,
    // A film with an explicit ordinal and incomplete metadata still occupies
    // that position. Do not move a later feature into its place.
    first_gap: Option<u32>,
    // A loose prefix with neither a runtime nor a position cannot support
    // release-order inference in the absence of a complete anchored set.
    unknown_runtime: bool,
}

fn subtitled_sequence(base: &str, films: &[&Film]) -> bool {
    if !distinctive(base) || films.len() < 3 {
        return false;
    }
    let mut subtitles = HashSet::new();
    films.iter().enumerate().all(|(i, film)| {
        if i == 0 && comparable_title(&film.name) == base {
            return true;
        }
        let Some((prefix, suffix)) = film.name.split_once(':') else {
            return false;
        };
        let subtitle = comparable_title(suffix);
        comparable_title(prefix) == base
            && subtitle.chars().any(char::is_alphabetic)
            && subtitles.insert(subtitle)
    })
}

#[derive(Default)]
pub(super) struct Requests {
    exact: HashMap<String, Choices>,
    sets: BTreeMap<SetKey, Vec<(u32, String)>>,
    series: HashMap<String, Sequence>,
    multipart: HashMap<PartKey, Vec<(Part, String)>>,
}

fn movie_key(r: &AxonCatalogRecord) -> Option<(String, Option<u32>)> {
    let AxonCatalogRecord::Movie { title, year, .. } = r else {
        return None;
    };
    let t = comparable_title(title);
    if t.is_empty() || !t.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some((t, year.trim().parse::<u32>().ok().filter(|y| *y >= 1000)))
}
fn part_key(key: &str, title: &str, year: u32) -> PartKey {
    (folder(key).to_owned(), title.to_owned(), year)
}
// Saving an original-title match replaces the displayed title with the IMDb
// primary title. Keep the filename alias for that part on subsequent searches.
// Membership still requires the same folder, year and verified IMDb identity.
// Use the same aliases when checking for newly added or hidden duplicates.
fn visit_parts(
    key: &str,
    row: &AxonCatalogRecord,
    title: &str,
    year: u32,
    mut visit: impl FnMut(PartKey, Part),
) {
    let Some(part) = split_part(row.raw_filename()) else {
        return;
    };
    visit(part_key(key, title, year), part);
    if !eligible(row) {
        let raw = release_name::read_file(row.raw_filename());
        let alias = comparable_title(&raw.title);
        if !alias.is_empty() && alias != title && raw.year.is_none_or(|y| y == year) {
            visit(part_key(key, &alias, year), part);
        }
    }
}

fn folder(key: &str) -> &str {
    key.rsplit_once(['/', '\\']).map_or("", |(p, _)| p)
}

// Check each original snapshot once. Only a visible sibling can still
// support an approval. Count hidden duplicates too, as they can make a
// previously complete set ambiguous even if every original member remains.
pub(crate) fn retain_current_sets<T>(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    proposed: &mut Vec<(T, AxonCatalogRecord)>,
    movie: impl Fn(&T) -> Option<&Suggestion>,
) {
    let mut groups = Vec::new();
    let mut seen = HashSet::new();
    for (source, _) in proposed.iter() {
        if let Some(group) = movie(source).and_then(|s| s.group.as_ref())
            && seen.insert(Arc::as_ptr(group))
        {
            groups.push(group);
        }
    }
    if groups.is_empty() {
        return;
    }
    let mut valid = HashSet::new();
    let mut counts = HashMap::new();
    let mut folders: HashMap<&str, (bool, bool)> = HashMap::new();
    parallel::select(
        groups.into_iter(),
        32,
        |group| group.current(catalog).then_some(group),
        |group| {
            valid.insert(Arc::as_ptr(group));
            counts.insert(group.key.clone(), 0usize);
            match &group.key {
                GroupKey::Numbered((folder, _)) => folders.entry(folder).or_default().0 = true,
                GroupKey::Multipart((folder, _, _)) => folders.entry(folder).or_default().1 = true,
            }
        },
    );
    if !folders.is_empty() {
        parallel::select(
            catalog.entries.iter().chain(hidden.iter()),
            128,
            |(key, row)| {
                if row.episode_numbers().is_some() {
                    return None;
                }
                let &(check_sets, check_parts) = folders.get(folder(key))?;
                let set = if check_sets {
                    numbered(key, row).map(|(key, _)| GroupKey::Numbered(key))
                } else {
                    None
                };
                let mut parts = Vec::new();
                if check_parts && let Some((title, Some(year))) = movie_key(row) {
                    visit_parts(key, row, &title, year, |id, _| {
                        parts.push(GroupKey::Multipart(id))
                    });
                }
                (set.is_some() || !parts.is_empty()).then_some((set, parts))
            },
            |(set, parts)| {
                for key in set.into_iter().chain(parts) {
                    if let Some(count) = counts.get_mut(&key) {
                        *count += 1;
                    }
                }
            },
        );
    }
    proposed.retain(|(source, _)| {
        let Some(group) = movie(source).and_then(|s| s.group.as_ref()) else {
            return true;
        };
        valid.contains(&Arc::as_ptr(group)) && counts.get(&group.key) == Some(&group.members.len())
    });
}

impl Requests {
    pub(super) fn new(catalog: &AxonDirectoryCatalog) -> Self {
        let mut req = Self::default();
        // Filename parsing, alias normalisation and part markers are local.
        // Build shared groups in catalogue order after each bounded slice.
        parallel::select(
            catalog.entries.iter(),
            256,
            |(key, row)| {
                if row.episode_numbers().is_some() {
                    return None;
                }
                let mut parts = Vec::new();
                let name = movie_key(row).and_then(|(name, year)| {
                    if let Some(year) = year {
                        visit_parts(key, row, &name, year, |id, part| parts.push((id, part)));
                    }
                    eligible(row).then_some(name)
                });
                let numbered = numbered(key, row);
                (name.is_some() || numbered.is_some() || !parts.is_empty())
                    .then_some((key, numbered, parts, name))
            },
            |(key, numbered, parts, name)| {
                if let Some((group, number)) = numbered {
                    req.sets
                        .entry(group)
                        .or_default()
                        .push((number, key.clone()));
                }
                for (id, part) in parts {
                    req.multipart
                        .entry(id)
                        .or_default()
                        .push((part, key.clone()));
                }
                if let Some(name) = name {
                    req.exact.entry(name).or_default();
                }
            },
        );
        for parts in req.multipart.values_mut() {
            parts.sort_unstable();
        }
        req.sets.retain(|(_, base), items| {
            items.sort_unstable();
            let anchored = items.len() > 1
                && items
                    .iter()
                    .enumerate()
                    .all(|(i, (n, _))| *n as usize == i + 1)
                && items
                    .iter()
                    .any(|(_, k)| anchor(&catalog.entries[k]).is_some());
            let numbered_sequels = distinctive(base)
                && items.last().is_some_and(|(n, _)| (2..=20).contains(n))
                && items.windows(2).all(|pair| pair[0].0 != pair[1].0);
            let usable = items.len() <= 256
                && (anchored || numbered_sequels)
                && items.iter().any(|(_, k)| eligible(&catalog.entries[k]));
            if usable {
                req.series.entry(base.clone()).or_default();
            }
            usable
        });
        req
    }
    pub(super) fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }
    #[cfg(test)]
    fn read(&mut self, reader: impl BufRead) -> io::Result<()> {
        super::missing::read_titles(reader, &HashSet::new(), Some(self), None).map(|_| ())
    }
    pub(super) fn observe(&mut self, title: &super::missing::Title<'_>) {
        let (id, kind, name, year, runtime, genre) = (
            title.id,
            title.kind,
            title.name,
            title.year,
            title.runtime,
            title.genre,
        );
        if !matches!(kind, b"movie" | b"tvMovie" | b"tvMiniSeries") {
            return;
        }
        let (primary, alias) = (&title.primary, &title.alias);
        let minutes = plain_number(runtime).filter(|m| *m > 0);
        let film = |year| Film {
            name: name.to_string(),
            year,
            id: title_id(id),
            minutes,
            genre: std::str::from_utf8(genre)
                .unwrap_or_default()
                .split(',')
                .filter(|g| *g != r"\N" && !missing(g))
                .collect::<Vec<_>>()
                .join(", "),
            series: kind == b"tvMiniSeries",
        };
        // Release order is only review evidence. Count feature films, never
        // shorts, bonus documentaries or titles without a confirmed runtime.
        let feature = !self.series.is_empty()
            && kind == b"movie"
            && minutes.is_none_or(|m| m >= 60)
            && !genre
                .split(|b| *b == b',')
                .any(|g| matches!(g, b"Short" | b"Documentary"));
        for title in std::iter::once(primary).chain(alias.as_ref()) {
            // An undated namesake rules out a unique title when the local
            // file has no release year either.
            if let Some(hits) = self.exact.get_mut(title) {
                match year {
                    Some(y) => hits.add(&film(y)),
                    None => hits.undated = true,
                }
            }
            if !feature {
                continue;
            }
            for end in title
                .match_indices(' ')
                .map(|(i, _)| i)
                .chain(std::iter::once(title.len()))
            {
                if let Some(set) = self.series.get_mut(&title[..end]) {
                    let position = sequel_number(&title[end..]);
                    if let (Some(year), Some(_)) = (year, minutes) {
                        let candidate = film(year);
                        set.films.add(&candidate);
                        if !set.films.uncertain
                            && let Some(n) = position
                            && let Some(previous) = set.ordinals.insert(candidate.id, n)
                            && previous != n
                        {
                            set.films.uncertain = true;
                        }
                    } else if let Some(n @ 1..) = position {
                        set.first_gap = Some(set.first_gap.map_or(n, |old| old.min(n)));
                    } else if minutes.is_some() {
                        // This is a full-length film without a release year.
                        // A numbered alias can still place it. Otherwise we
                        // cannot tell which of the dated films it precedes.
                        let base = &title[..end];
                        let numbered_alias =
                            std::iter::once(primary).chain(alias.as_ref()).any(|name| {
                                name.strip_prefix(base)
                                    .and_then(|rest| rest.strip_prefix(' '))
                                    .and_then(sequel_number)
                                    .is_some_and(|n| n > 0)
                            });
                        if !numbered_alias {
                            set.films.undated = true;
                        }
                    } else {
                        set.unknown_runtime = true;
                    }
                }
            }
        }
    }

    pub(super) fn for_review(&self, catalog: &AxonDirectoryCatalog) -> Vec<Suggestion> {
        self.matches(catalog, true)
    }

    #[cfg(test)]
    fn suggestions(&self, catalog: &AxonDirectoryCatalog) -> Vec<Suggestion> {
        self.matches(catalog, false)
    }

    // Resolve groups first. Exact, numbered and alternative matches can then
    // use the same pass over eligible files, preserving catalogue order.
    fn matches(&self, catalog: &AxonDirectoryCatalog, review: bool) -> Vec<Suggestion> {
        let groups = self.group_matches(catalog, review);
        let mut result = Vec::new();
        parallel::select(
            catalog.entries.iter(),
            128,
            |(key, row)| {
                if !eligible(row) {
                    return None;
                }
                let pick = self.pick(row, groups.get(key.as_str()), review)?;
                Some((key, row, pick))
            },
            |(key, row, pick)| {
                let mut push = |film: &Film, evidence, group| {
                    result.push(Suggestion {
                        key: key.clone(),
                        before: row.clone(),
                        film: film.clone(),
                        rating: None,
                        evidence,
                        group,
                    });
                };
                match pick {
                    Pick::Direct(film, evidence) => push(film, evidence, None),
                    Pick::Group(hit) => push(hit.film, hit.evidence, Some(hit.group.clone())),
                    Pick::Alternatives(films) => {
                        for film in films {
                            push(film, Evidence::Alternative, None);
                        }
                    }
                }
            },
        );
        if review {
            parallel::for_each_mut(&mut result, 256, |suggestion| {
                suggestion.film.genre =
                    crate::Core::unsorted_providers::clean_genres(&suggestion.film.genre);
            });
        }
        result
    }

    fn pick<'a>(
        &'a self,
        row: &AxonCatalogRecord,
        group: Option<&'a GroupMatch<'a>>,
        review: bool,
    ) -> Option<Pick<'a>> {
        let exact =
            movie_key(row).and_then(|(name, year)| self.exact.get(&name).map(|hits| (hits, year)));
        if let Some((hits, year)) = exact
            && let Some(film) = hits.unique(year)
            && !film.series
        {
            return Some(Pick::Direct(
                film,
                if year.is_some() {
                    Evidence::TitleYear
                } else {
                    Evidence::UniqueTitle
                },
            ));
        }
        if let Some(hit) = group {
            return Some(Pick::Group(hit));
        }
        let (hits, year) = exact?;
        if !review || hits.uncertain || split_part(row.raw_filename()).is_some() {
            return None;
        }
        // Adjacent releases are alternatives only when the stated year
        // has no release. Keep remakes in year and IMDb identity order.
        let exact_year = year.is_some_and(|y| hits.by_id.values().any(|f| f.year == y));
        let mut films: Vec<_> = hits
            .by_id
            .values()
            .filter(|f| {
                !f.series
                    && year.is_none_or(|y| y == f.year || (!exact_year && y.abs_diff(f.year) == 1))
            })
            .collect();
        films.sort_unstable_by(|a, b| a.year.cmp(&b.year).then_with(|| a.id.cmp(&b.id)));
        (!films.is_empty()).then_some(Pick::Alternatives(films))
    }

    fn group_matches<'a>(
        &'a self,
        catalog: &AxonDirectoryCatalog,
        review: bool,
    ) -> HashMap<&'a str, GroupMatch<'a>> {
        let mut result = HashMap::new();
        // Every eligible part was indexed only under its own display
        // title. Filename aliases are reserved for already matched parts.
        parallel::select(
            self.multipart.iter(),
            32,
            |(id, parts)| {
                let (_, title, year) = id;
                let film = self.exact.get(title)?.unique(Some(*year))?;
                if !film.series
                    || !(2..=256).contains(&parts.len())
                    || !parts.iter().any(|(_, key)| eligible(&catalog.entries[key]))
                    || parts.iter().enumerate().any(|(i, (part, k))| {
                        let row = &catalog.entries[k];
                        part.number as usize != i + 1
                            || part
                                .total
                                .is_some_and(|total| total as usize != parts.len())
                            || (!eligible(row) && anchor(row).as_deref() != Some(film.id.as_str()))
                    })
                {
                    return None;
                }
                let group = Group::new(GroupKey::Multipart(id.clone()), catalog, parts);
                Some((parts, film, group))
            },
            |(parts, film, group)| {
                for (_, key) in parts {
                    result.insert(
                        key.as_str(),
                        GroupMatch {
                            film,
                            evidence: Evidence::Miniseries,
                            group: group.clone(),
                        },
                    );
                }
            },
        );
        parallel::select(
            self.sets.iter(),
            32,
            |(id, items)| {
                let (films, anchored, group) = self.sequence(catalog, id, items, review)?;
                Some((items, films, anchored, group))
            },
            |(items, films, anchored, group)| {
                for (n, key) in items {
                    result.entry(key.as_str()).or_insert_with(|| GroupMatch {
                        film: films[*n as usize - 1],
                        evidence: if anchored {
                            Evidence::Position(*n)
                        } else {
                            Evidence::Alternative
                        },
                        group: group.clone(),
                    });
                }
            },
        );
        result
    }

    // Unanchored subtitled sequences are review-only. Always use the
    // full IMDb sequence so files 2 and 5 keep their actual positions.
    fn sequence<'a>(
        &'a self,
        catalog: &AxonDirectoryCatalog,
        id: &SetKey,
        items: &[(u32, String)],
        review: bool,
    ) -> Option<(Vec<&'a Film>, bool, Arc<Group>)> {
        let base = &id.1;
        let set = &self.series[base];
        let hits = &set.films;
        let &(last, _) = items.last()?;
        if hits.uncertain
            || hits.undated
            || last as usize > hits.by_id.len()
            || set.first_gap.is_some_and(|n| n <= last)
        {
            return None;
        }
        let mut films: Vec<_> = hits.by_id.values().collect();
        films.sort_unstable_by_key(|f| f.year);
        if films.windows(2).any(|pair| pair[0].year == pair[1].year)
            || films.iter().enumerate().any(|(i, film)| {
                set.ordinals
                    .get(&film.id)
                    .is_some_and(|n| *n as usize != i + 1)
            })
        {
            return None;
        }
        // Positions are positive and distinct, so equal counts with a
        // bounded last position imply a complete 1..N set.
        let group = Group::new(GroupKey::Numbered(id.clone()), catalog, items);
        let anchored = items.len() == films.len() && group.members.iter().any(|r| r.imdb.is_some());
        if !anchored && (!review || set.unknown_runtime || !subtitled_sequence(base, &films)) {
            return None;
        }
        for ((n, _), member) in items.iter().zip(&group.members) {
            let f = films[*n as usize - 1];
            if !member.eligible && member.imdb.as_deref() != Some(f.id.as_str()) {
                return None;
            }
            if !anchored
                && release_name::read_file(&member.raw)
                    .year
                    .is_some_and(|y| y != f.year)
            {
                return None;
            }
            if let Some((title, year)) = &member.title {
                if year.is_some_and(|y| y != f.year) {
                    return None;
                }
                if !anchored
                    && member.eligible
                    && (split_part(&member.raw).is_some()
                        || !title.rsplit_once(' ').is_some_and(|(prefix, suffix)| {
                            prefix == base && suffix.parse::<u32>().ok() == Some(*n)
                        }))
                {
                    return None;
                }
                if member.eligible
                    && self.exact.get(title).is_some_and(|h| {
                        h.uncertain
                            || (year.is_none() && h.undated)
                            || h.by_id.values().any(|other| other.id != f.id)
                    })
                {
                    return None;
                }
            }
        }
        Some((films, anchored, group))
    }
}

pub(super) fn attach_ratings(matches: &mut [Suggestion], ratings: &Ratings) {
    parallel::for_each_mut(matches, 256, |suggestion| {
        suggestion.rating = ratings.of(&suggestion.film.id);
    });
}

#[cfg(test)]
pub(crate) fn find_in(
    catalog: &AxonDirectoryCatalog,
    now: u64,
    cancel: &AtomicBool,
    dir: &std::path::Path,
) -> Result<Vec<Suggestion>, String> {
    search_in(catalog, SearchScope::Unmatched, now, cancel, dir).map(|found| found.movies)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ambiguity_tests {
    use super::*;
    use crate::Core::{
        omdb::{FileFacts, unmatched_record},
        parser::ParsedMediaFilename,
    };

    fn file(path: &str, title: &str, year: Option<&str>) -> AxonCatalogRecord {
        unmatched_record(
            &ParsedMediaFilename {
                title: title.into(),
                year: year.map(str::to_owned),
                ..Default::default()
            },
            FileFacts::new(Path::new(path), Default::default()),
            1,
        )
    }

    fn search(catalog: &AxonDirectoryCatalog, data: &str) -> Vec<Suggestion> {
        let mut req = Requests::new(catalog);
        let input = [HEADER, b"\n", data.as_bytes()].concat();
        req.read(input.as_slice()).unwrap();
        req.suggestions(catalog)
    }

    #[test]
    fn undated_namesakes_veto_unique_title_on_primary_and_original_aliases() {
        let known = "tt9800077001\tmovie\tAmber Hills\tAmber Hills\t0\t2016\t\\N\t91\tDrama\n";
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, year) in [("dated", Some("2016")), ("unknown", None)] {
            catalog
                .entries
                .insert(key.into(), file("Amber Hills.mkv", "Amber Hills", year));
        }
        assert_eq!(search(&catalog, known).len(), 2);
        for names in ["Amber Hills\tAutumn", "Autumn\tAmber Hills"] {
            let other = format!("tt9800077002\tmovie\t{names}\t0\t\\N\t\\N\t96\tDrama\n");
            for data in [format!("{other}{known}"), format!("{known}{other}")] {
                let found = search(&catalog, &data);
                assert_eq!(found.len(), 1);
                assert_eq!(found[0].key, "dated");
            }
        }
    }

    #[test]
    fn approving_one_original_title_part_keeps_the_rest_reviewable() {
        let mut catalog = AxonDirectoryCatalog::default();
        let names = [
            "Set/Distant.Lake.2012.Part1.mkv",
            "Set/Distant.Lake.2012.Part2.mkv",
            "Set/Distant.Lake.2012.Part3.mkv",
        ];
        for key in names {
            catalog
                .entries
                .insert(key.into(), file(key, "Distant Lake", Some("2012")));
        }
        let data =
            "tt9800077201\ttvMiniSeries\tFar Waters\tDistant Lake\t0\t2012\t2012\t190\tDrama\n";
        for (index, key) in names.into_iter().enumerate() {
            let found = search(&catalog, data);
            assert_eq!(
                found.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(),
                names[index..]
            );
            let mut pending = found
                .into_iter()
                .map(|s| {
                    assert_eq!(s.evidence, Evidence::Miniseries);
                    let row = s.accepted(&catalog, 10).unwrap();
                    (s, row)
                })
                .collect::<Vec<_>>();
            retain_current_sets(&catalog, &BTreeMap::new(), &mut pending, |s| Some(s));
            assert_eq!(pending.len(), names.len() - index);
            let (_, approved) = pending.remove(0);
            assert_eq!(movie_key(&approved).unwrap().0, "far waters");
            assert_eq!(approved.title_imdb_id(), "tt9800077201");
            catalog.entries.insert(key.into(), approved);
        }
        assert!(search(&catalog, data).is_empty());
    }

    #[test]
    fn explicit_part_counts_and_conflicting_markers_block_incomplete_sets() {
        let data =
            "tt9800077202\ttvMiniSeries\tNorth Lake\tNorth Lake\t0\t2014\t2014\t160\tDrama\n";
        for (ending, count) in [
            ("Part_2_of_2", 2),
            ("Part2of2", 2),
            ("Pt2", 2),
            ("Part 2 of 3", 0),
            ("Part2of4", 0),
            ("Part2.CD1", 0),
        ] {
            let mut catalog = AxonDirectoryCatalog::default();
            for suffix in ["Disc1", ending] {
                let key = format!("Shelf/North.Lake.2014.{suffix}.mkv");
                catalog
                    .entries
                    .insert(key.clone(), file(&key, "North Lake", Some("2014")));
            }
            assert_eq!(search(&catalog, data).len(), count, "{ending}");
        }
    }

    #[test]
    fn a_collection_can_use_original_titles_without_ignoring_conflicting_positions() {
        let mut catalog = AxonDirectoryCatalog::default();
        for n in 1..=3 {
            let key = format!("Shelf/Copper Ridge {n}.mkv");
            let mut row = file(&key, &format!("Copper Ridge {n}"), None);
            if n == 1
                && let AxonCatalogRecord::Movie { imdb_id, .. } = &mut row
            {
                *imdb_id = "tt9800077301".into();
            }
            catalog.entries.insert(key, row);
        }
        let data = "tt9800077301\tmovie\tMist\tCopper Ridge Dawn\t0\t2011\t\\N\t91\tDrama\n\
                    tt9800077302\tmovie\tRain\tCopper Ridge Part II\t0\t2013\t\\N\t92\tDrama\n\
                    tt9800077303\tmovie\tMoon\tCopper Ridge Part III\t0\t2016\t\\N\t93\tDrama\n";
        let found = search(&catalog, data);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].evidence, Evidence::Position(2));
        assert!(search(&catalog, &data.replace("Rain", "Copper Ridge Part III")).is_empty());
        assert!(search(&catalog, &data.replace("Ridge Part III", "Ridge Part IV")).is_empty());
        let approved = found[0].accepted(&catalog, 30).unwrap();
        catalog.entries.insert(found[0].key.clone(), approved);
        let remaining = search(&catalog, data);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].evidence, Evidence::Position(3));
        assert_eq!(remaining[0].title(), "Moon (2016)");
    }

    #[test]
    fn new_numbered_files_and_hidden_parts_only_block_their_own_group() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, title, year) in [
            ("Set/Bridge 1.mkv", "Bridge North", Some("2012")),
            ("Set/Bridge 2.mkv", "Bridge 2", None),
            ("Set/River Part1.mkv", "River", Some("2018")),
            ("Set/River Part2.mkv", "River", Some("2018")),
            ("Set/Glade.mkv", "Glade", Some("2019")),
        ] {
            catalog.entries.insert(key.into(), file(key, title, year));
        }
        if let Some(AxonCatalogRecord::Movie { imdb_id, .. }) =
            catalog.entries.get_mut("Set/Bridge 1.mkv")
        {
            *imdb_id = "tt9800077101".into();
        }
        let found = search(
            &catalog,
            "tt9800077101\tmovie\tBridge North\tBridge North\t0\t2012\t\\N\t95\tDrama\n\
             tt9800077102\tmovie\tBridge South\tBridge South\t0\t2014\t\\N\t93\tDrama\n\
             tt9800077103\ttvMiniSeries\tRiver\tRiver\t0\t2018\t2018\t172\tDrama\n\
             tt9800077104\tmovie\tGlade\tGlade\t0\t2019\t\\N\t98\tDrama\n",
        );
        assert_eq!(found.len(), 4);
        let mut batch: Vec<_> = found
            .into_iter()
            .map(|s| {
                let row = s.accepted(&catalog, 3).unwrap();
                (s, row)
            })
            .collect();
        let other = "Other/Bridge 2.mp4";
        catalog
            .entries
            .insert(other.into(), file(other, "Bridge 2", None));
        retain_current_sets(&catalog, &BTreeMap::new(), &mut batch, |s| Some(s));
        assert_eq!(batch.len(), 4);
        let new = "Set/Bridge 2.mp4";
        catalog
            .entries
            .insert(new.into(), file(new, "Bridge 2", None));
        retain_current_sets(&catalog, &BTreeMap::new(), &mut batch, |s| Some(s));
        assert_eq!(batch.len(), 3);
        let duplicate = "Set/River Part2.mp4";
        let hidden =
            BTreeMap::from([(duplicate.to_owned(), file(duplicate, "River", Some("2018")))]);
        retain_current_sets(&catalog, &hidden, &mut batch, |s| Some(s));
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].0.key, "Set/Glade.mkv");
    }
}
