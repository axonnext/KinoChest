//! A user-requested pass for episodes whose provider uses another numbering order.
//! No local title, file path or identifier is sent to IMDb.
use super::*;
use crate::Core::{
    lookup::{self, same_season_title},
    merge, models, omdb, parallel, scores,
};

// Only the requested seasons' titles are retained. Repeated conflicting rows
// invalidate the title, even when one spelling happens to match a local name.
pub(super) type Titles = HashMap<u64, Option<(String, String)>>;

// Keep names and genre bytes in the current TSV window. Normalising a title
// and its alias is independent of the ordered conflict checks in each index.
pub(super) struct Title<'a> {
    pub id: u64,
    pub kind: &'a [u8],
    pub name: &'a str,
    pub original: Option<&'a str>,
    pub primary: String,
    pub alias: Option<String>,
    pub year: Option<u32>,
    pub end: &'a [u8],
    pub runtime: &'a [u8],
    pub genre: &'a [u8],
}

enum Observation<'a> {
    Episode(u64, Option<(String, String)>),
    Production(Title<'a>),
}

pub(super) fn read_titles(
    reader: impl BufRead,
    wanted: &HashSet<u64>,
    mut movies: Option<&mut movies::Requests>,
    mut television: Option<&mut tv::Requests>,
) -> io::Result<Titles> {
    use crate::Core::omdb::comparable_title;
    let mut titles = Titles::new();
    let films = movies.is_some();
    let shows = television.is_some();
    batches::<9>(reader, HEADER, |rows| {
        let (saw_data, observations) = rows.parse(|fields, out| {
            let [
                id,
                kind,
                primary,
                original,
                adult,
                start,
                end,
                runtime,
                genre,
            ] = fields;
            let film = films && matches!(kind, b"movie" | b"tvMovie" | b"tvMiniSeries");
            let show = shows && matches!(kind, b"tvSeries" | b"tvMiniSeries") && adult == b"0";
            if !film && !show && wanted.is_empty() {
                return true;
            }
            let Some(id) = title_number(id) else {
                return false;
            };
            let episode = !wanted.is_empty() && wanted.contains(&id);
            if episode {
                let name = |value: &[u8]| {
                    std::str::from_utf8(value)
                        .ok()
                        .filter(|s| *s != r"\N" && !scores::missing(s))
                        .unwrap_or("")
                        .to_owned()
                };
                let pair = (name(primary), name(original));
                let value = (kind == b"tvEpisode" && !(pair.0.is_empty() && pair.1.is_empty()))
                    .then_some(pair);
                out.push(Observation::Episode(id, value));
            }
            if (!film && !show) || adult != b"0" {
                return true;
            }
            let valid =
                |s: &&str| *s != r"\N" && !scores::missing(s) && !s.chars().any(char::is_control);
            let Some(name) = std::str::from_utf8(primary).ok().filter(valid) else {
                return episode;
            };
            let original = std::str::from_utf8(original)
                .ok()
                .filter(|s| *s != name)
                .filter(valid);
            let primary = comparable_title(name);
            let alias = original.map(comparable_title).filter(|s| *s != primary);
            out.push(Observation::Production(Title {
                id,
                kind,
                name,
                original,
                primary,
                alias,
                year: plain_number(start).filter(|n| (1000..=9999).contains(n)),
                end,
                runtime,
                genre,
            }));
            true
        });
        for observation in observations.into_iter().flatten() {
            match observation {
                Observation::Production(title) => {
                    if let Some(tv) = television.as_deref_mut() {
                        tv.observe(&title);
                    }
                    if let Some(req) = movies.as_deref_mut() {
                        req.observe(&title);
                    }
                }
                Observation::Episode(id, value) => {
                    let previous = titles.entry(id).or_insert_with(|| value.clone());
                    if *previous != value {
                        *previous = None;
                    }
                }
            }
        }
        saw_data
    })?;
    Ok(titles)
}

struct Request<'a> {
    key: &'a str,
    record: &'a AxonCatalogRecord,
    parent: Option<u64>,
    id: Option<u64>,
    number_only: Option<u32>,
    title: Cow<'a, str>,
    season: Option<u32>,
}

/// Outer None means conflicting or malformed evidence. Some(None) means
/// there is no evidence. A valid page alone can identify an older import.
pub(crate) fn identity(field: &str, url: &str) -> Option<Option<u64>> {
    let stored = if scores::missing(field) {
        None
    } else if let Some(id) = title_number(field.trim().as_bytes()) {
        Some(id)
    } else {
        Some(title_number(omdb::provider_imdb_id(field)?.as_bytes())?)
    };
    let linked = if scores::missing(url) {
        None
    } else {
        Some(title_number(page_id(url)?.as_bytes())?)
    };
    if matches!((stored, linked), (Some(a), Some(b)) if a != b) {
        return None;
    }
    Some(stored.or(linked))
}

// Title comparison ignores articles and punctuation. Use the actual
// placeholder instead, so a named episode or a conflicting printed number
// cannot be mistaken for missing evidence.
pub(crate) fn placeholder(name: &str, season: Option<u32>, number: u32) -> bool {
    scores::missing(name)
        || name.trim().eq_ignore_ascii_case("episode")
        || printed_position_matches(name, season, number) == Some(true)
}

fn printed_position(name: &str) -> Option<(Option<u32>, u32)> {
    let mut words = name.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("episode") {
        return None;
    }
    let position = words.next()?;
    if words.next().is_some() {
        return None;
    }
    let position = position.strip_prefix('#').unwrap_or(position);
    if let Some((s, e)) = position.split_once('.') {
        return Some((
            Some(plain_number(s.as_bytes())?),
            plain_number(e.as_bytes())?,
        ));
    }
    Some((None, plain_number(position.as_bytes())?))
}

// A printed number must agree even when the other IMDb title supplies a matching name.
fn printed_position_matches(name: &str, season: Option<u32>, number: u32) -> Option<bool> {
    let (s, n) = printed_position(name)?;
    Some(n == number && (s.is_none() || s == season))
}

pub(super) fn titles_fit_position(primary: &str, original: &str, season: u32, number: u32) -> bool {
    [primary, original]
        .into_iter()
        .all(|title| printed_position_matches(title, Some(season), number) != Some(false))
}

// Require the full IMDb placeholder, including the season, but compare its
// numbers as numbers so that padding on either side of the dot is harmless.
fn numbered_titles_agree(primary: &str, original: &str, season: u32, number: u32) -> bool {
    let mut found = false;
    for name in [primary, original] {
        if name.starts_with("Episode #") && printed_position(name) == Some((Some(season), number)) {
            found = true;
        } else if !name.is_empty() && written_episode(name) != Some(number) {
            return false;
        }
    }
    found
}

/// The confirmation and the worker must agree on which files are searchable.
pub(crate) fn can_check_missing(record: &AxonCatalogRecord) -> bool {
    request("", record).is_some()
}

// Older rows can have a generic name even when the filename identifies
// the episode. Use the same evidence for matching and missing ratings.
pub(super) fn local_episode_title(record: &AxonCatalogRecord) -> Cow<'_, str> {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        season_number,
        episode_number,
        ..
    } = record
    else {
        unreachable!()
    };
    if placeholder(episode_name, *season_number, *episode_number)
        && let Some(title) = lookup::rating_filename_title(record)
    {
        return Cow::Owned(title);
    }
    Cow::Borrowed(episode_name)
}

fn request<'a>(key: &'a str, record: &'a AxonCatalogRecord) -> Option<Request<'a>> {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id,
        episode_imdb_url,
        series_imdb_id,
        series_imdb_url,
        episode_name,
        season_number,
        details,
        ..
    } = record
    else {
        return None;
    };
    if !scores::imdb_label(&details.imdb_rating).is_empty() {
        return None;
    }
    let parent = identity(series_imdb_id, series_imdb_url)?;
    let id = identity(episode_imdb_id, episode_imdb_url)?;
    if id == parent {
        return None;
    }
    let mut number_only = None;
    let mut label = Cow::Borrowed(episode_name.as_str());
    if id.is_none() {
        label = local_episode_title(record);
        let title = lookup::episode_stem(&label);
        if scores::missing(title) || !same_season_title(title, title) {
            // Follow the daily lookup rule only when there is no title to
            // contradict it. TVDb/TMDB IDs can use another episode order.
            let (_, _, n) = episode_to_look_for(record)?;
            if n == 0 || !placeholder(episode_name, *season_number, n) {
                return None;
            }
            number_only = Some(n);
        } else if !title.chars().any(char::is_alphabetic) {
            return None;
        }
    }
    Some(Request {
        key,
        record,
        parent,
        id,
        number_only,
        title: label,
        season: *season_number,
    })
}

// Match a fully written label only when it independently names the same
// position as the file and the IMDb title. No bare number is a title.
fn written_episode(name: &str) -> Option<u32> {
    const SMALL: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    let text = name.trim().to_ascii_lowercase().replace('-', " ");
    let mut words = text.split_whitespace();
    if words.next()? != "episode" {
        return None;
    }
    let word = words.next()?;
    let number = if let Some(n) = SMALL.iter().position(|x| *x == word) {
        n
    } else {
        let base = 10 * (2 + TENS.iter().position(|x| *x == word)?);
        if let Some(unit) = words.next() {
            base + 1 + SMALL[1..10].iter().position(|x| *x == unit)?
        } else {
            base
        }
    };
    (number > 0 && words.next().is_none()).then_some(number as u32)
}

// A saved label may predate a rename. Respect explicit episode titles
// independently, including translations confirmed by the same IMDb row.
pub(super) fn filename_agrees(
    file: Option<&str>,
    label: &str,
    primary: &str,
    original: &str,
) -> bool {
    // Each spelling is evidence for the same episode. Unnumbered aliases
    // must not bridge two explicitly different parts, even in translation.
    let mut parts = [file.unwrap_or_default(), label, primary, original]
        .into_iter()
        .filter_map(|name| lookup::episode_parts(name).1);
    if let Some(first) = parts.next()
        && parts.any(|number| number != first)
    {
        return false;
    }
    file.is_none_or(|file| {
        same_season_title(file, label)
            || same_season_title(file, primary)
            || same_season_title(file, original)
    })
}

fn candidate(
    q: &Request<'_>,
    listing: &SeriesListing,
    titles: &Titles,
    neighbour_check: bool,
) -> Option<u64> {
    if let Some(n) = q.number_only {
        return title_number(listed_episode(listing, q.season, n).ok()??.as_bytes());
    }
    // Saved episode IDs were checked directly during the streaming pass.
    debug_assert!(q.id.is_none());
    let mut chosen = None;
    let (_, local) = q.record.episode_numbers()?;
    let file = lookup::rating_filename_title(q.record);
    let written = q.season.is_some()
        && written_episode(&q.title) == Some(local)
        && file.as_deref().and_then(written_episode) == Some(local);
    let alternate = file
        .as_deref()
        .filter(|title| q.season.is_none() && tv::similar_spelling(&q.title, title));
    for &(season, number, id) in &listing.rows {
        if q.season.is_some_and(|s| s != season) || (q.season.is_none() && season == 0) {
            continue;
        }
        let (primary, original) = titles.get(&id)?.as_ref()?;
        let exact = same_season_title(&q.title, primary) || same_season_title(&q.title, original);
        let prefix = alternate.is_some_and(|title| {
            same_season_title(title, primary) || same_season_title(title, original)
        });
        if prefix && listed_episode(listing, None, local).ok()?? != title_id(id) {
            return None;
        }
        let numbered =
            written && number == local && numbered_titles_agree(primary, original, season, number);
        if !exact && !numbered && !prefix {
            continue;
        }
        if !titles_fit_position(primary, original, season, number) {
            return None;
        }
        // Only the independently verified neighbour recovery can
        // override a conflicting filename. It is checked again below.
        if !neighbour_check && !filename_agrees(file.as_deref(), &q.title, primary, original) {
            return None;
        }
        let entry = (season, number, id);
        if chosen.is_some_and(|prior| prior != entry) {
            return None;
        }
        chosen = Some(entry);
    }
    let (season, number, id) = chosen?;
    // Also reject an ID repeated at a different position, or another ID
    // claiming the same number. Never use numbering to break a title tie.
    (listed_episode(listing, Some(season), number).ok()?? == title_id(id)).then_some(id)
}

/// Whether IMDb's `listed` title is the stored `title`, its letters' case aside (compared as
/// search compares them, every letter's case and both spellings of an accent alike).
fn is_stored_title(listed: &str, title: &str) -> bool {
    crate::Core::shelf::search_key(listed.trim()) == crate::Core::shelf::search_key(title.trim())
}

// A different filename title is not itself a match. For this one path
// require the stored name at the exact number plus the two confirmed IMDb
// episodes on either side. Rules for verified provider-order swaps are
// deliberately separate.
fn verifies_neighbours(
    q: &Request<'_>,
    id: u64,
    proof: &merge::TitleCheck,
    listings: &Listings,
    titles: &Titles,
    pages: &EpisodePages,
) -> bool {
    let (Some(parent), Some(season), Some((_, number))) =
        (q.parent, q.season, q.record.episode_numbers())
    else {
        return false;
    };
    let Some(listing) = listings.get(&parent) else {
        return false;
    };
    if listed_episode(listing, Some(season), number).ok().flatten() != Some(title_id(id)) {
        return false;
    }
    let Some(Some((a, b))) = titles.get(&id) else {
        return false;
    };
    if ![a, b].iter().any(|name| is_stored_title(name, &q.title)) {
        return false;
    }
    for neighbour in &proof.neighbours {
        if !matches!(pages.get(&neighbour.id), Some(Some(page))
            if page.parent == parent && page.position() == Some((season, neighbour.number)))
            || listed_episode(listing, Some(season), neighbour.number)
                .ok()
                .flatten()
                != Some(title_id(neighbour.id))
        {
            return false;
        }
        let Some(Some((a, b))) = titles.get(&neighbour.id) else {
            return false;
        };
        if !titles_fit_position(a, b, season, neighbour.number)
            || (!same_season_title(&neighbour.title, a) && !same_season_title(&neighbour.title, b))
        {
            return false;
        }
    }
    for &(s, _, other) in &listing.rows {
        if s != season {
            continue;
        }
        let Some(Some((a, b))) = titles.get(&other) else {
            return false;
        };
        for name in [a, b] {
            if same_season_title(&proof.filename_title, name)
                || proof
                    .neighbours
                    .iter()
                    .any(|n| n.id != other && same_season_title(&n.title, name))
            {
                return false;
            }
        }
    }
    true
}

// Copies of one episode may have incomplete or zero-padded provider IDs.
// Only compare known positive IDs within the same provider. Keep conflicts
// even when a third copy has no native identity at all.
#[derive(Default)]
struct EpisodeOwners {
    position: Option<(Option<u32>, u32)>,
    alternate: Option<(Option<u32>, u32)>,
    unverified_order: bool,
    series_imdb: Option<u64>,
    series_tvdb: Option<u64>,
    series_tmdb: Option<u64>,
    tvdb: Option<u64>,
    tmdb: Option<u64>,
    conflict: bool,
}

impl EpisodeOwners {
    fn single_position(&self) -> bool {
        !self.conflict && self.alternate.is_none()
    }
}

// Different providers can assign the same number to unrelated shows.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum ClaimSeries {
    Imdb(u64),
    Tvdb(u64),
    Tmdb(u64),
}

#[derive(Default)]
pub(crate) struct Claims {
    owners: HashMap<u64, EpisodeOwners>,
    by_tvdb: HashMap<u64, u64>,
    by_tmdb: HashMap<u64, u64>,
    by_position: HashMap<(ClaimSeries, Option<u32>, u32), Option<u64>>,
}

/// Conflicting fields reserve both readable pages. A missing field or
/// page alone is valid, but a disputed pair must never approve a match.
enum StoredPages {
    Single(u64),
    Disputed([Option<u64>; 2]),
}

fn stored_pages(record: &AxonCatalogRecord) -> Option<StoredPages> {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id,
        episode_imdb_url,
        ..
    } = record
    else {
        return None;
    };
    if let Some(id) = title_number(rating_id(record).as_bytes()) {
        return Some(StoredPages::Single(id));
    }
    identity(episode_imdb_id, episode_imdb_url)
        .is_none()
        .then(|| {
            StoredPages::Disputed([
                identity(episode_imdb_id, "").flatten(),
                identity("", episode_imdb_url).flatten(),
            ])
        })
}

/// Parse provider identities independently. Only the coordinator changes
/// the indexes, in order, so a late conflict still blocks earlier copies.
#[derive(Clone, Copy)]
struct EpisodeClaim {
    position: (Option<u32>, u32),
    series: Option<u64>,
    disputed: bool,
    parents: [Option<u64>; 2],
    show_tvdb: Option<u64>,
    show_tmdb: Option<u64>,
    tvdb: Option<u64>,
    tmdb: Option<u64>,
    unverified_order: bool,
}

impl EpisodeClaim {
    fn read(record: &AxonCatalogRecord) -> Option<Self> {
        let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_number,
            series_imdb_id,
            series_imdb_url,
            series_tvdb_id,
            series_tmdb_id,
            episode_tvdb_id,
            episode_tmdb_id,
            ..
        } = record
        else {
            return None;
        };
        let series = identity(series_imdb_id, series_imdb_url);
        // A disputed parent cannot confirm a match. Reserve both readable
        // sides so that neither position can be claimed by another page.
        let parents = match series {
            Some(parent) => [parent, None],
            None => [
                identity(series_imdb_id, "").flatten(),
                identity("", series_imdb_url).flatten(),
            ],
        };
        Some(Self {
            position: (*season_number, *episode_number),
            series: series.flatten(),
            disputed: series.is_none(),
            parents,
            show_tvdb: models::native_id(series_tvdb_id),
            show_tmdb: models::native_id(series_tmdb_id),
            tvdb: models::native_id(episode_tvdb_id),
            tmdb: models::native_id(episode_tmdb_id),
            unverified_order: series.flatten().is_none() || uses_provider_order(record),
        })
    }

    fn stored(record: &AxonCatalogRecord) -> Option<(Self, StoredPages)> {
        let pages = stored_pages(record)?;
        Some((Self::read(record)?, pages))
    }
}

impl Claims {
    pub(crate) fn existing<'a>(entries: impl Iterator<Item = &'a AxonCatalogRecord>) -> Self {
        let mut claims = Self::default();
        claims.add_records(entries);
        claims
    }

    fn add_records<'a>(&mut self, entries: impl Iterator<Item = &'a AxonCatalogRecord>) {
        parallel::select(entries, 256, EpisodeClaim::stored, |(claim, pages)| {
            self.observe_pages(claim, pages)
        });
    }

    pub(crate) fn observe_record(&mut self, record: &AxonCatalogRecord) {
        if let Some((claim, pages)) = EpisodeClaim::stored(record) {
            self.observe_pages(claim, pages);
        }
    }

    fn observe_pages(&mut self, claim: EpisodeClaim, pages: StoredPages) {
        match pages {
            StoredPages::Single(id) => self.record_claim(id, claim),
            StoredPages::Disputed(pages) => {
                for id in pages.into_iter().flatten() {
                    self.record_claim(id, claim);
                    self.owners.entry(id).or_default().conflict = true;
                }
            }
        }
    }

    pub(super) fn observe(&mut self, id: u64, record: &AxonCatalogRecord) {
        if let Some(claim) = EpisodeClaim::read(record) {
            self.record_claim(id, claim);
        }
    }

    fn record_claim(&mut self, id: u64, claim: EpisodeClaim) {
        let EpisodeClaim {
            position,
            series,
            disputed,
            parents: [first, second],
            show_tvdb,
            show_tmdb,
            tvdb,
            tmdb,
            unverified_order,
        } = claim;
        // Copies with the same native identity must agree on the IMDb page.
        for (index, key) in [(&mut self.by_tvdb, tvdb), (&mut self.by_tmdb, tmdb)] {
            if let Some(key) = key {
                let prior = *index.entry(key).or_insert(id);
                if prior != id {
                    self.owners.entry(prior).or_default().conflict = true;
                    self.owners.entry(id).or_default().conflict = true;
                }
            }
        }
        let owner = self.owners.entry(id).or_default();
        // Keep both raw slots. All checks except a verified numbering
        // lookup still require exactly one position.
        if *owner.position.get_or_insert(position) != position {
            owner.conflict |= *owner.alternate.get_or_insert(position) != position;
        }
        owner.unverified_order |= unverified_order;
        owner.conflict |= disputed;
        // A new numbered match must agree with the known episode in
        // each slot, even if the providers list the show in different orders.
        for parent in [
            first.map(ClaimSeries::Imdb),
            second.map(ClaimSeries::Imdb),
            show_tvdb.map(ClaimSeries::Tvdb),
            show_tmdb.map(ClaimSeries::Tmdb),
        ]
        .into_iter()
        .flatten()
        {
            let slot = self
                .by_position
                .entry((parent, position.0, position.1))
                .or_insert(Some(id));
            if *slot != Some(id) {
                *slot = None;
            }
        }
        for (known, raw) in [
            (&mut owner.series_imdb, series),
            (&mut owner.series_tvdb, show_tvdb),
            (&mut owner.series_tmdb, show_tmdb),
            (&mut owner.tvdb, tvdb),
            (&mut owner.tmdb, tmdb),
        ] {
            if let Some(value) = raw {
                owner.conflict |= *known.get_or_insert(value) != value;
            }
        }
    }

    fn consistent(&self, id: u64) -> bool {
        self.owners
            .get(&id)
            .is_some_and(|owner| owner.single_position())
    }

    pub(crate) fn permits_number(&self, id: u64, proofs: &NumberProofs) -> bool {
        let Some(proof) = proofs.get(&id) else {
            return self.consistent_match(id);
        };
        let Some(owner) = self.owners.get(&id) else {
            return false;
        };
        if owner.conflict || owner.series_imdb != Some(proof.parent) {
            return false;
        }
        let slots = [(Some(proof.season), proof.episode), (None, proof.absolute)];
        if owner.position.is_none_or(|pos| !slots.contains(&pos))
            || owner
                .alternate
                .is_some_and(|pos| owner.unverified_order || !slots.contains(&pos))
        {
            return false;
        }
        // One of the two slots may have no local copy. A different page in
        // either slot, on any known series ID, still vetoes this assignment.
        [
            Some(ClaimSeries::Imdb(proof.parent)),
            owner.series_tvdb.map(ClaimSeries::Tvdb),
            owner.series_tmdb.map(ClaimSeries::Tmdb),
        ]
        .into_iter()
        .flatten()
        .all(|show| {
            slots.into_iter().all(|(season, number)| {
                self.by_position
                    .get(&(show, season, number))
                    .is_none_or(|slot| *slot == Some(id))
            })
        })
    }

    fn permits_assignment(&self, id: u64, row: &AxonCatalogRecord, proofs: &NumberProofs) -> bool {
        // Native episodes can legitimately be in another order. A verified
        // numbering proof reserves both slots even for a named episode.
        if uses_provider_order(row) {
            self.consistent(id)
        } else {
            self.permits_number(id, proofs)
        }
    }

    pub(crate) fn consistent_match(&self, id: u64) -> bool {
        self.owners
            .get(&id)
            .is_some_and(|owner| owner.series_imdb.is_some())
            && self.all_slots_agree(id)
    }

    // A direct TVDb or TMDB result can identify an episode before the
    // series has an IMDb page. It must still agree with every other owner.
    pub(crate) fn permits_scan_link(
        &self,
        row: &AxonCatalogRecord,
        by_title: bool,
        proofs: &NumberProofs,
    ) -> bool {
        let Some(id) = title_number(rating_id(row).as_bytes()) else {
            return false;
        };
        let Some(parent) = crate::Core::scanner::series_identity(row) else {
            return false;
        };
        if by_title {
            if parent.is_none() {
                return false;
            }
            if proofs.contains_key(&id) {
                return self.permits_number(id, proofs);
            }
        }
        self.all_slots_agree(id)
    }

    fn all_slots_agree(&self, id: u64) -> bool {
        // Check every known series, including those supplied only by a
        // second copy. A direct native link can predate the IMDb series ID.
        self.owners.get(&id).is_some_and(|owner| {
            let Some((season, number)) = owner.position else {
                return false;
            };
            owner.single_position()
                && [
                    owner.series_imdb.map(ClaimSeries::Imdb),
                    owner.series_tvdb.map(ClaimSeries::Tvdb),
                    owner.series_tmdb.map(ClaimSeries::Tmdb),
                ]
                .into_iter()
                .flatten()
                .all(|show| self.by_position.get(&(show, season, number)) == Some(&Some(id)))
        })
    }

    fn permits_witness(&self, parent: u64, id: u64, season: Option<u32>, number: u32) -> bool {
        // Only the file being matched has to be selected. A supporting
        // episode can be unmatched, but neither its page nor its position
        // may be claimed by a different episode elsewhere in the library.
        self.by_position
            .get(&(ClaimSeries::Imdb(parent), season, number))
            .is_none_or(|slot| *slot == Some(id))
            && self.owners.get(&id).is_none_or(|owner| {
                owner.single_position()
                    && owner.position == Some((season, number))
                    && owner.series_imdb.is_none_or(|known| known == parent)
            })
    }

    fn witnesses_agree(&self, suggestion: &tv::Suggestion) -> bool {
        suggestion
            .witness_ids()
            .all(|(parent, id, season, number)| self.permits_witness(parent, id, season, number))
    }
}

/// Check all proposed records against one live snapshot, before any approved
/// file can change what another file sees. An unchanged file can become
/// ambiguous if a different file was matched during download or verification.
pub(crate) fn retain_consistent_matches<'a, T: Sync>(
    current: impl Iterator<Item = &'a AxonCatalogRecord>,
    proposed: &mut Vec<(T, AxonCatalogRecord)>,
    television: impl Fn(&T) -> Option<&tv::Suggestion> + Sync,
) {
    if !proposed
        .iter()
        .any(|(_, row)| row.episode_numbers().is_some())
    {
        return;
    }
    let mut claims = Claims::existing(current);
    claims.add_records(proposed.iter().map(|(_, row)| row));
    let keep = |(source, row): &(T, AxonCatalogRecord)| {
        row.episode_numbers().is_none()
            || (title_number(rating_id(row).as_bytes())
                .is_some_and(|id| claims.consistent_match(id))
                && television(source).is_none_or(|s| claims.witnesses_agree(s)))
    };
    if proposed.len() < 256 {
        proposed.retain(keep);
    } else {
        let mut permitted = parallel::map_limit(proposed, proposed.len() / 128, keep).into_iter();
        proposed.retain(|_| permitted.next().expect("one decision per proposal"));
    }
}

// The latest completed search can explain a gap. A series rating check,
// cancelled request or download failure is never proof of a missing score.
// Share the results with the window without adding fields to the catalogue.
#[derive(Clone, Debug, Default)]
pub(crate) struct RatingNotes(Arc<BTreeMap<String, (AxonCatalogRecord, &'static str)>>);

impl RatingNotes {
    fn add(&mut self, catalog: &AxonDirectoryCatalog, key: &str, why: &'static str) {
        if let Some(snapshot) = catalog.entries.get(key) {
            Arc::make_mut(&mut self.0).insert(key.to_owned(), (snapshot.clone(), why));
        }
    }
    pub(crate) fn reason(&self, key: &str, current: &AxonCatalogRecord) -> Option<&'static str> {
        let (snapshot, note) = self.0.get(key)?;
        if !current.missing_episode_rating() {
            return None;
        }
        if snapshot == current {
            return Some(*note);
        }
        // A routine check can advance either timestamp without changing the
        // identity of the file. Only ignore these stamps for display.
        let mut saved = snapshot.clone();
        saved.set_imdb_rated_unix_secs(current.imdb_rated_unix_secs());
        saved.set_imdb_listed_unix_secs(current.imdb_listed_unix_secs());
        same_rating_target(&saved, current).then_some(*note)
    }
    #[cfg(test)]
    pub(crate) fn for_test(key: &str, record: &AxonCatalogRecord, reason: &'static str) -> Self {
        Self(Arc::new(BTreeMap::from([(
            key.to_owned(),
            (record.clone(), reason),
        )])))
    }
}
impl MissingRatings {
    pub(super) fn score_updates(&self) -> HashMap<&str, (&str, &str)> {
        self.changes
            .iter()
            .map(|(key, _, id, score)| (key.as_str(), (id.as_str(), score.as_str())))
            .collect()
    }

    pub(crate) fn notes(&self) -> &RatingNotes {
        &self.notes
    }
}
const NOT_LISTED: &str = "Episode not listed";
const CONFLICT: &str = "Episode link conflict";
const UNCERTAIN: &str = "Title not verified";
const NO_SCORE: &str = "No score in IMDb data";

#[derive(Debug, Default)]
pub struct MissingRatings {
    numbering: NumberProofs,
    notes: RatingNotes,
    // Original rows are retained only for proposed series-link repairs.
    // Normal ratings continue using the snapshot in changes.
    originals: BTreeMap<String, (AxonCatalogRecord, Option<Box<merge::TitleCheck>>)>,
    changes: Vec<(String, AxonCatalogRecord, String, String)>,
    now: u64,
}

#[cfg(test)]
pub(crate) fn find_missing_in(
    catalog: &AxonDirectoryCatalog,
    now: u64,
    cancel: &AtomicBool,
    directory: &std::path::Path,
) -> Result<MissingRatings, String> {
    search_in(catalog, SearchScope::Episodes, now, cancel, directory).map(|found| found.episodes)
}

/// Several copies, or every gap in a long season, can need the same
/// titles. Visit each requested show's listing once. Absolute numbering
/// includes all regular seasons, but specials still need an explicit request.
fn include_requested_titles(
    requests: &[Request<'_>],
    listings: &Listings,
    needed: &mut HashSet<u64>,
) {
    let mut seasons = HashMap::<u64, HashSet<Option<u32>>>::new();
    for q in requests {
        if q.id.is_none()
            && q.number_only.is_none()
            && let Some(parent) = q.parent
        {
            seasons.entry(parent).or_default().insert(q.season);
        }
    }
    for (parent, requested) in seasons {
        let Some(listing) = listings.get(&parent) else {
            continue;
        };
        let regular = requested.contains(&None);
        for &(season, _, id) in &listing.rows {
            if (regular && season > 0) || requested.contains(&Some(season)) {
                needed.insert(id);
            }
        }
    }
}

/// Only compare local evidence with immutable IMDb data here. Record
/// competing claims and explanations later, in the original request order.
fn resolve_page(
    q: &Request<'_>,
    proof: Option<&merge::TitleCheck>,
    verified_pages: &EpisodePages,
    listings: &Listings,
    titles: &Titles,
) -> Result<u64, &'static str> {
    let id = if let Some(id) = q.id {
        // A missing position is acceptable for an existing page. A
        // contradictory parent or numbered slot always disqualifies it.
        let page = verified_pages
            .get(&id)
            .ok_or(NOT_LISTED)?
            .as_ref()
            .ok_or(CONFLICT)?;
        if q.parent.is_some_and(|saved| saved != page.parent) {
            return Err(CONFLICT);
        }
        if let Some((season, number)) = page.position()
            && listings
                .get(&page.parent)
                .and_then(|rows| listed_episode(rows, Some(season), number).ok().flatten())
                != Some(title_id(id))
        {
            return Err(CONFLICT);
        }
        id
    } else {
        let rows = q
            .parent
            .and_then(|parent| listings.get(&parent))
            .ok_or(NOT_LISTED)?;
        candidate(q, rows, titles, proof.is_some()).ok_or_else(|| match q.number_only {
            Some(n) => match listed_episode(rows, q.season, n) {
                Err(()) => CONFLICT,
                Ok(None) => NOT_LISTED,
                Ok(Some(_)) => UNCERTAIN,
            },
            None => UNCERTAIN,
        })?
    };
    if let Some(proof) = proof
        && !verifies_neighbours(q, id, proof, listings, titles, verified_pages)
    {
        return Err(UNCERTAIN);
    }
    Ok(id)
}

/// All three commands share this pipeline. The episode listing limits which
/// episode titles we keep. The same pass over the titles feeds movie matching.
/// Do not publish either result until every required stream has been validated.
pub(super) fn collect(
    catalog: &AxonDirectoryCatalog,
    scope: SearchScope,
    now: u64,
    cancel: &AtomicBool,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    source: Source,
    omdb: Option<&mut omdb::OmdbClient>,
) -> Result<SearchResults, String> {
    let active = || {
        if cancel.load(Ordering::Relaxed) {
            Err("IMDb download cancelled".to_owned())
        } else {
            Ok(())
        }
    };
    active()?;
    let mut films = scope
        .matches()
        .then(|| movies::Requests::new(catalog))
        .filter(|r| !r.is_empty());
    let mut television = if scope.matches() {
        tv::Requests::new(catalog)
    } else {
        tv::Requests::default()
    };
    // Film and TV matches use the same download. A TV search needs the
    // series identities before it can narrow down the list of episode titles.
    let mut replay = if television.is_empty() {
        None
    } else {
        let mut file = source.replayable(BASICS, cancel)?;
        source.read_replay(
            BASICS,
            "Matching series on this computer",
            &mut file,
            cancel,
            |reader| {
                read_titles(
                    reader,
                    &HashSet::new(),
                    films.as_mut(),
                    Some(&mut television),
                )
            },
        )?;
        Some(file)
    };
    active()?;
    let recoveries = if scope.episodes() {
        merge::rating_recoveries(catalog, hidden)
    } else {
        BTreeMap::new()
    };
    let mut requests = Vec::new();
    if scope.episodes() {
        parallel::select(
            catalog.entries.iter(),
            256,
            |(key, row)| request(key, recoveries.get(key).map_or(row, |p| &p.row)),
            |item| requests.push(item),
        );
    }
    let mut result = SearchResults::default();
    result.episodes.now = now;
    let series: HashSet<_> = requests
        .iter()
        .filter_map(|q| q.parent)
        .chain(television.series_ids())
        .collect();
    // Verify each saved page against the full stream. A second parent can
    // be outside the set of series requested for this library.
    let pages: HashSet<_> = requests
        .iter()
        .filter_map(|q| q.id)
        .chain(
            recoveries
                .values()
                .filter_map(|v| v.check.as_deref())
                .flat_map(|p| p.neighbours.iter().map(|n| n.id)),
        )
        .collect();
    let mut verified_pages = HashMap::new();
    let read_pages = |reader: &mut dyn BufRead| {
        read_listings_with(reader, &series, |id, parent, season, episode| {
            // A saved episode page cannot also be a series, even if
            // all its children are outside the requested listings.
            if pages.contains(&parent) {
                verified_pages.insert(parent, None);
            }
            if pages.contains(&id) {
                observe_page(&mut verified_pages, id, parent, season, episode);
                return true;
            }
            false
        })
    };
    let listings = if series.is_empty() && pages.is_empty() {
        Listings::new()
    } else if requests
        .iter()
        .any(|q| q.parent.is_none() && q.id.is_some())
    {
        // A saved episode page can reveal its parent too late to see a
        // competing entry earlier in the stream. Replay only for newly
        // discovered, numbered series, without another network request.
        let mut file = source.replayable(EPISODES_FILE, cancel)?;
        let mut rows = source.read_replay(
            EPISODES_FILE,
            "Checking episode pages on this computer",
            &mut file,
            cancel,
            read_pages,
        )?;
        let additional: HashSet<_> = requests
            .iter()
            .filter(|q| q.parent.is_none())
            .filter_map(|q| verified_pages.get(&q.id?)?.as_ref())
            .filter(|page| page.position().is_some() && !series.contains(&page.parent))
            .map(|page| page.parent)
            .collect();
        if !additional.is_empty() {
            rows.extend(source.read_replay(
                EPISODES_FILE,
                "Checking episode positions on this computer",
                &mut file,
                cancel,
                |reader| read_listings(reader, &additional),
            )?);
        }
        rows
    } else {
        source.read(EPISODES_FILE, cancel, read_pages)?
    };
    active()?;
    let positions = television.positions(catalog, &listings);
    let mut needed = tv::requested_titles(&positions, &listings);
    include_requested_titles(&requests, &listings, &mut needed);
    active()?;
    let titles = if let Some(file) = replay.as_mut() {
        if needed.is_empty() {
            Titles::new()
        } else {
            source.read_replay(
                BASICS,
                "Checking episode titles on this computer",
                file,
                cancel,
                |reader| read_titles(reader, &needed, None, None),
            )?
        }
    } else if needed.is_empty() && films.is_none() {
        Titles::new()
    } else {
        source.read(BASICS, cancel, |reader| {
            read_titles(reader, &needed, films.as_mut(), None)
        })?
    };
    active()?;
    drop(replay);
    if let Some(films) = films {
        result.movies = films.for_review(catalog);
    }
    let mut candidates = Vec::new();
    // Two distinct local episodes cannot acquire one ID from a shared title.
    // Existing matches count, including ones which already have ratings.
    let mut claims = if requests.is_empty() && positions.is_empty() {
        Claims::default()
    } else {
        Claims::existing(catalog.entries.values().chain(hidden.values()))
    };
    parallel::try_project(
        requests.iter(),
        64,
        |q| {
            active()?;
            let proof = recoveries.get(q.key).and_then(|r| r.check.as_deref());
            Ok::<_, String>((
                q,
                resolve_page(q, proof, &verified_pages, &listings, &titles),
            ))
        },
        |item| {
            active()?;
            let (q, resolved) = item?;
            let id = match resolved {
                Ok(id) => id,
                Err(why) => {
                    result.episodes.notes.add(catalog, q.key, why);
                    return Ok::<(), String>(());
                }
            };
            if q.id.is_none() {
                claims.observe(id, q.record);
                // A unique title can confirm a page in a different order.
                // Bridge two numbering systems only when this file's own
                // position independently gives that same page.
                if let (Some(parent), Some((season, number))) =
                    (q.parent, q.record.episode_numbers())
                    && !uses_provider_order(q.record)
                    && (q.number_only.is_some()
                        || listed_episode(&listings[&parent], season, number)
                            == Ok(Some(title_id(id))))
                {
                    remember_numbering(
                        &mut result.episodes.numbering,
                        &listings[&parent],
                        parent,
                        id,
                        season,
                        number,
                    );
                }
            }
            candidates.push((q, id));
            Ok(())
        },
    )?;
    let suggestions = tv::suggestions(positions, &listings, &titles);
    // Convert accepted copies into small claims on the worker. Keep the
    // suggestions themselves in place and in their original order.
    let mut keep = Vec::with_capacity(suggestions.len());
    parallel::try_project(
        suggestions.iter(),
        64,
        |suggestion| {
            active()?;
            let row = suggestion.accepted(catalog, now);
            Ok::<_, String>((suggestion.id, row.as_ref().and_then(EpisodeClaim::read)))
        },
        |answer| {
            let (id, claim) = answer?;
            keep.push(claim.is_some());
            if let Some(claim) = claim {
                claims.record_claim(id, claim);
            }
            Ok::<_, String>(())
        },
    )?;
    active()?;
    let mut keep = keep.into_iter();
    result.television = suggestions;
    result.television.retain(|s| {
        keep.next().expect("one decision per suggestion")
            && claims.consistent_match(s.id)
            && claims.witnesses_agree(s)
    });
    // All competing claims are known now. An episode we cannot safely
    // identify must not trigger a ratings download on its own.
    candidates.retain(|(q, id)| {
        let permitted = if recoveries.contains_key(q.key) {
            claims.consistent_match(*id)
                && recoveries[q.key].check.as_deref().is_none_or(|check| {
                    check
                        .neighbours
                        .iter()
                        .all(|n| claims.consistent_match(n.id))
                })
        } else {
            q.id.is_some() || claims.permits_assignment(*id, q.record, &result.episodes.numbering)
        };
        if !permitted {
            result.episodes.notes.add(catalog, q.key, CONFLICT);
        }
        permitted
    });
    if candidates.is_empty() && result.movies.is_empty() && result.television.is_empty() {
        active()?;
        return Ok(result);
    }
    let ratings = source.read(RATINGS_FILE, cancel, |reader| Ratings::read(reader, now))?;
    movies::attach_ratings(&mut result.movies, &ratings);
    // Only the candidates which survived the full identity and claim checks
    // can be sent to OMDb. Keep its scores separate from the shared IMDb table.
    let supplemental = if let Some(client) = omdb {
        let missing: BTreeSet<_> = candidates
            .iter()
            .map(|(_, id)| *id)
            .filter(|id| ratings.score_tenths(*id).is_none())
            .collect();
        match &source {
            Source::Public(_, progress, _) if !missing.is_empty() => progress(Progress {
                stage: OMDB_EPISODES,
                received: 0,
                total: None,
            }),
            _ => {}
        }
        supplementary_scores(client, &missing, &listings, &verified_pages, cancel)?
    } else {
        HashMap::new()
    };
    for (q, number) in candidates {
        let id = title_id(number);
        if let Some(score) = ratings
            .by_number(number)
            .or_else(|| supplemental.get(&number).cloned())
        {
            if let Some(recovery) = recoveries.get(q.key) {
                result.episodes.originals.insert(
                    q.key.to_owned(),
                    (catalog.entries[q.key].clone(), recovery.check.clone()),
                );
            }
            result
                .episodes
                .changes
                .push((q.key.to_owned(), q.record.clone(), id, score));
        } else {
            result.episodes.notes.add(catalog, q.key, NO_SCORE);
        }
    }
    active()?;
    // A combined search saves episode scores before it opens the review.
    // Include only updates this search actually proposes for each witness.
    tv::attach_ratings(&mut result.television, &ratings, &result.episodes);
    result.ratings = Some(Arc::new(ratings));
    Ok(result)
}

/// IMDb's daily list can identify a new episode before the ratings file
/// includes it. A season response can cover several gaps in one request.
/// Match its page AND position against IMDb's listing, never the local order.
/// A missing or incomplete season can still be checked by exact episode ID.
fn supplementary_scores(
    client: &mut omdb::OmdbClient,
    missing: &BTreeSet<u64>,
    listings: &Listings,
    pages: &EpisodePages,
    cancel: &AtomicBool,
) -> Result<HashMap<u64, String>, String> {
    let mut scores = HashMap::new();
    if missing.is_empty() || !client.has_api_key() {
        return Ok(scores);
    }
    // A title match can supply an ID which wasn't in the saved-page set.
    // Index only the missing rows, once, including absolute-number matches.
    let mut positions = EpisodePages::new();
    for (&parent, listing) in listings {
        for &(season, episode, id) in &listing.rows {
            if missing.contains(&id) && !pages.contains_key(&id) {
                observe_page(&mut positions, id, parent, Some(season), Some(episode));
            }
        }
    }
    let page_for = |id: u64| {
        pages
            .get(&id)
            .or_else(|| positions.get(&id))
            .copied()
            .flatten()
    };
    // Fill the season cache first. A later season can expose a conflicting
    // episode ID and invalidate an earlier season. A quota error must stop
    // further requests without throwing away answers already downloaded.
    // Nor may each remaining score wait for its own time-out when the connection is lost.
    let mut asking = Asking::default();
    for &id in missing {
        if cancel.load(Ordering::Relaxed) {
            return Err("IMDb download cancelled".into());
        }
        if let Some(page) = page_for(id)
            && let Some((season, _)) = page.position()
        {
            let series = title_id(page.parent);
            if asking.possible(&series) {
                asking.season(&series, client.load_score_season(&series, season))?;
            }
        }
    }
    // An unnumbered IMDb page may have an OMDb detail with coordinates
    // but no score. Check its own season even if no other file requested
    // it. Never use the file's numbers or contradict a known IMDb field.
    let mut detail_slots = HashMap::new();
    for &id in missing {
        if cancel.load(Ordering::Relaxed) {
            return Err("IMDb download cancelled".into());
        }
        let Some(page) = page_for(id).filter(|page| page.position().is_none()) else {
            continue;
        };
        let series = title_id(page.parent);
        let episode = title_id(id);
        if !asking.possible(&series) {
            continue;
        }
        let reply = client.episode_rating_by_id(&episode, &series);
        let Some(score) = asking.answer(&series, reply)? else {
            continue;
        };
        // The detail reader can also return a cached season score. Defer
        // those until all cross-season conflicts have been checked.
        let position = client.cached_episode_position(&series, &episode);
        if !score.is_empty()
            && position.is_none_or(|(s, n)| {
                client
                    .cached_page_score_at(&series, s, n, &episode)
                    .is_some()
            })
        {
            scores.insert(id, score);
            continue;
        }
        let Some((season, number)) = position else {
            continue;
        };
        if page.season.is_some_and(|s| s != season) || page.number.is_some_and(|n| n != number) {
            continue;
        }
        detail_slots.insert(id, (season, number));
        asking.season(&series, client.load_score_season(&series, season))?;
    }
    for &id in missing {
        if cancel.load(Ordering::Relaxed) {
            return Err("IMDb download cancelled".into());
        }
        let Some(page) = page_for(id) else {
            continue;
        };
        let series = title_id(page.parent);
        let episode = title_id(id);
        if let Some((season, number)) = page.position().or_else(|| detail_slots.get(&id).copied())
            && let Some(score) =
                client.cached_episode_score(&(series.clone(), season), number, &episode)
        {
            scores.insert(id, score.to_owned());
            continue;
        }
        if page.position().is_none() || !asking.possible(&series) {
            continue;
        }
        let reply = client.episode_rating_by_id(&episode, &series);
        if let Some(score) = asking.answer(&series, reply)?
            && !score.is_empty()
        {
            scores.insert(id, score);
        }
    }
    Ok(scores)
}

/// Whether OMDb can still be asked in this search.
#[derive(Default)]
struct Asking {
    ended: bool,
    failures: crate::Core::replies::Failures,
}

impl Asking {
    fn possible(&self, series: &str) -> bool {
        !self.ended && !self.failures.only_about(series)
    }

    /// What OMDb answered about a series, if it did. `Err` when the search was cancelled.
    fn answer<T>(
        &mut self,
        series: &str,
        reply: Result<T, omdb::OmdbError>,
    ) -> Result<Option<T>, String> {
        use crate::Core::omdb::OmdbError;
        match reply {
            Err(OmdbError::Cancelled) => return Err("IMDb download cancelled".into()),
            Err(OmdbError::Fatal(_)) => self.ended = true,
            Err(OmdbError::Transient(_)) => self.ended |= self.failures.add(series),
            Err(OmdbError::NotFound(_) | OmdbError::InvalidRecord(_)) => self.failures.clear(),
            Ok(answer) => {
                self.failures.clear();
                return Ok(Some(answer));
            }
        }
        Ok(None)
    }

    /// The same for a season's list. `false` stands for one that this search has already asked
    /// for: that is no sign that OMDb answers.
    fn season(&mut self, series: &str, reply: Result<bool, omdb::OmdbError>) -> Result<(), String> {
        if !matches!(reply, Ok(false)) {
            self.answer(series, reply)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub fn apply_missing(catalog: &mut AxonDirectoryCatalog, found: &MissingRatings) -> Vec<String> {
    apply_missing_with_hidden(catalog, &BTreeMap::new(), found)
}

// The series page and poster loader can fill or refresh these fields while
// a search runs. None of them identifies the episode or supplies its score.
pub(super) fn copy_series_details(before: &mut AxonCatalogRecord, current: &AxonCatalogRecord) {
    before.set_series_plot(current.series_plot());
    before.set_series_imdb_rating(current.series_imdb_rating());
    if before.poster_url() != current.poster_url() {
        before.set_poster_url(current.poster_url().to_owned());
    }
}

// Preserve series, watched and shelf edits. The episode, its own rating,
// identifiers, timestamps and file must still match.
fn same_rating_target(before: &AxonCatalogRecord, current: &AxonCatalogRecord) -> bool {
    if current == before {
        return true;
    }
    let mut expected = before.clone();
    expected.set_watched(current.is_watched());
    expected.set_shelf_genre(current.shelf_genre().to_owned());
    copy_series_details(&mut expected, current);
    current == &expected
}

pub fn apply_missing_with_hidden(
    catalog: &mut AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    found: &MissingRatings,
) -> Vec<String> {
    let mut saved = Vec::new();
    if found.changes.is_empty() {
        return saved;
    }
    // Another episode may have acquired an ID while the downloads were in
    // progress. Validate the complete batch before changing the first row.
    let mut claims = Claims::existing(catalog.entries.values().chain(hidden.values()));
    let mut recoveries = if found.originals.is_empty() {
        BTreeMap::new()
    } else {
        merge::rating_recoveries(catalog, hidden)
    };
    // Compare snapshots and read provider IDs on the shared workers. Keep
    // only references between windows. A normal rating should not reserve
    // space for an entire replacement episode in the pending list.
    let mut pending = Vec::new();
    parallel::select(
        found.changes.iter(),
        128,
        |change| {
            let (key, before, id, _) = change;
            let current = catalog.entries.get(key)?;
            let repair = found.originals.get(key);
            let row = if let Some((original, check)) = repair {
                let rebuilt = recoveries.get(key)?;
                if &rebuilt.check != check || !same_rating_target(original, current) {
                    return None;
                }
                &rebuilt.row
            } else {
                current
            };
            if !same_rating_target(before, row) {
                return None;
            }
            let claim = if rating_id(row).is_empty() {
                title_number(id.as_bytes()).zip(EpisodeClaim::read(row))
            } else {
                None
            };
            Some((change, repair, claim))
        },
        |(change, repair, claim)| {
            if let Some((id, claim)) = claim {
                claims.record_claim(id, claim);
            }
            pending.push((change, repair));
        },
    );
    for ((key, _, id, score), repair) in pending {
        let Some(current) = catalog.entries.get_mut(key) else {
            continue;
        };
        // An explicit episode match may follow a different provider order.
        // A repaired series link must additionally have a free local slot.
        let mut proposed = if let Some((_, check)) = repair {
            if !title_number(id.as_bytes()).is_some_and(|n| claims.consistent_match(n))
                || check.as_deref().is_some_and(|proof| {
                    proof
                        .neighbours
                        .iter()
                        .any(|n| !claims.consistent_match(n.id))
                })
            {
                continue;
            }
            let Some(rebuilt) = recoveries.remove(key) else {
                continue;
            };
            Some(rebuilt.row)
        } else {
            None
        };
        let record = proposed.as_mut().unwrap_or(current);
        if rating_id(record).is_empty() {
            if !title_number(id.as_bytes())
                .is_some_and(|n| claims.permits_assignment(n, record, &found.numbering))
                || !record.set_episode_imdb_id(id)
            {
                continue;
            }
            record.set_imdb_listed_unix_secs(found.now);
        }
        record.set_title_imdb_rating(score);
        record.set_imdb_rated_unix_secs(found.now);
        if let Some(corrected) = proposed {
            *current = corrected;
        }
        saved.push(key.clone());
    }
    if !found.originals.is_empty() && !saved.is_empty() {
        catalog.reindex_series_with_hidden(hidden);
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        omdb::{FileFacts, unmatched_record},
        parser::ParsedMediaFilename,
    };
    use std::io::Write;

    fn duplicate(tvdb: &str, tmdb: &str) -> AxonCatalogRecord {
        let parsed = ParsedMediaFilename {
            title: "Fictional Test Series".into(),
            season: Some(1),
            episode: Some(4),
            episode_title: Some("Wind Over Glass".into()),
            ..Default::default()
        };
        let facts = FileFacts::new(std::path::Path::new("four.mkv"), Default::default());
        let mut record = unmatched_record(&parsed, facts, 1);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            episode_tvdb_id,
            episode_tmdb_id,
            ..
        } = &mut record
        {
            *series_imdb_id = "tt9000000001".into();
            *episode_tvdb_id = tvdb.into();
            *episode_tmdb_id = tmdb.into();
        }
        record
    }

    fn title_reply(row: &AxonCatalogRecord, rows: &[(u32, u32, u64, &str, &str)]) -> Option<u64> {
        let q = request("ep", row)?;
        let listing = SeriesListing {
            rows: rows.iter().map(|&(s, n, id, _, _)| (s, n, id)).collect(),
            ..Default::default()
        };
        let titles = rows
            .iter()
            .map(|&(_, _, id, a, b)| (id, Some((a.into(), b.into()))))
            .collect();
        candidate(&q, &listing, &titles, false)
    }

    #[test]
    fn a_stored_title_is_listed_in_every_letter_case() {
        for title in ["The Long Night", "Ἰθάκη", "Die Straße", "Éclat"] {
            assert!(is_stored_title(title, &format!("  {title} ")));
            for variant in crate::Core::shelf::case_variants(title) {
                assert!(is_stored_title(&variant, title), "{title} as {variant}");
                assert!(is_stored_title(title, &variant), "{variant} as {title}");
            }
        }
        assert!(!is_stored_title("The Long Night", "The Long Nights"));
    }

    #[test]
    fn padded_positions_recover_written_titles_only_with_agreeing_evidence() {
        let slots = [
            (2, 7, 107, "Episode #02.07", "Episode #2.7"),
            (2, 8, 108, "", "Episode #02.08"),
        ];
        for (number, word) in [(7, "Seven"), (8, "Eight")] {
            let mut row = duplicate("4321", "");
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_name,
                season_number,
                episode_number,
                ..
            } = &mut row
            {
                *episode_name = format!("Episode {word}");
                *season_number = Some(2);
                *episode_number = number;
            }
            row.set_raw_filename(format!("Show.S02E{number:02}.Episode.{word}.mkv"));
            assert_eq!(title_reply(&row, &slots), Some(100 + u64::from(number)));
            let padded = format!("Episode #02.{number:02}");
            for other in ["Episode #01.07", "Episode #02.09", "A Different Title"] {
                assert_eq!(title_reply(&row, &[(2, number, 101, &padded, other)]), None);
            }
            let short = format!("Episode #{number:02}");
            assert_eq!(title_reply(&row, &[(2, number, 101, &short, "")]), None);
            row.set_raw_filename(format!("Show.S02E{number:02}.Episode.Five.mkv"));
            assert_eq!(title_reply(&row, &slots), None);
        }
    }

    #[test]
    fn matching_alias_does_not_override_a_conflicting_printed_position() {
        let mut row = duplicate("4321", "");
        row.set_raw_filename("Show.S01E04.Wind.Over.Glass.mkv".into());
        for (other, expected) in [
            ("Episode #01.04", Some(101)),
            ("Episode #1.5", None),
            ("Episode #2.4", None),
        ] {
            assert_eq!(
                title_reply(&row, &[(1, 4, 101, "Wind Over Glass", other)]),
                expected
            );
        }
    }

    #[test]
    fn written_titles_require_agreement_with_filename_and_listing() {
        let mut row = duplicate("4321", "");
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = "Episode Four".into();
        }
        let slot = (1, 4, 101, "Episode #1.4", "Episode #1.4");
        for (filename, ok) in [
            ("Show.S01E04.Episode.Four.mkv", true),
            ("Show.S01E05.Episode.Four.mkv", false),
            ("Show.S01E04.mkv", false),
            ("Show.S01E04.Episode.Five.mkv", false),
        ] {
            row.set_raw_filename(filename.into());
            assert_eq!(title_reply(&row, &[slot]), ok.then_some(101));
        }
        row.set_raw_filename("Show.S01E04.Episode.Four.mkv".into());
        assert_eq!(
            title_reply(&row, &[(1, 4, 101, "Episode #1.4", "New World")]),
            None
        );
        assert_eq!(
            title_reply(&row, &[slot, (1, 5, 102, "Episode Four", "Episode Four")]),
            None
        );
        assert_eq!(
            title_reply(&row, &[(1, 5, 101, "Episode #1.4", "Episode #1.4")]),
            None
        );
        assert_eq!(
            title_reply(&row, &[slot, (1, 4, 102, "Other", "Other")]),
            None
        );
        assert_eq!(written_episode("Episode Twenty-Two"), Some(22));
        assert_eq!(written_episode("Episode Ninety Nine"), Some(99));
        for title in [
            "Episode Zero",
            "Episode Eight Days",
            "One",
            "The Episode Four",
            "Episode Thirty Ten",
            "Episode Three (1)",
        ] {
            assert_eq!(written_episode(title), None);
        }
    }

    #[test]
    fn a_padded_part_matches_a_unique_imdb_title_without_breaking_ties() {
        let mut row = duplicate("4321", "");
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = "Wind Over Glass (01)".into();
        }
        row.set_raw_filename("Show S01E04 Wind Over Glass (01).mkv".into());
        let first = (1, 7, 101, "Wind Over Glass (1)", "Wind Over Glass (1)");
        let second = (1, 4, 102, "Wind Over Glass (2)", "Wind Over Glass (2)");
        assert_eq!(title_reply(&row, &[second, first]), Some(101));
        assert_eq!(title_reply(&row, &[second]), None);
        let duplicate = (1, 8, 103, "Wind Over Glass (01)", "Wind Over Glass (01)");
        assert_eq!(title_reply(&row, &[first, duplicate]), None);
        row.set_raw_filename("Show S01E04 Wind Over Glass (02).mkv".into());
        assert_eq!(title_reply(&row, &[first]), None);
    }

    #[test]
    fn a_filename_title_blocks_a_number_only_reply_in_another_order() {
        let mut row = duplicate("", "");
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = "Episode".into();
        }
        row.set_raw_filename("Fictional.Test.Series.S01E04.Wind.Over.Glass.mkv".into());
        assert!(episode_to_look_for(&row).is_none());
        let wrong = (1, 4, 101, "Dust", "Dust");
        assert_eq!(title_reply(&row, &[wrong]), None);
        assert_eq!(
            title_reply(
                &row,
                &[wrong, (1, 7, 103, "Wind Over Glass", "Wind Over Glass")]
            ),
            Some(103)
        );
        row.set_raw_filename("Fictional.Test.Series.S01E04.mkv".into());
        assert_eq!(episode_to_look_for(&row).unwrap().2, 4);
    }

    #[test]
    fn absolute_prefixes_must_identify_the_same_show_number_and_unique_title() {
        let mut row = duplicate("456", "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            season_number,
            episode_number,
            ..
        } = &mut row
        {
            *episode_name = "Willie".into();
            *season_number = None;
            *episode_number = 1;
        }
        let alt = (1, 1, 101, "Willy", "Willy");
        let file = "1. Willy - Fictional Test Series (1994) Episode 1.mkv";
        row.set_raw_filename(file.into());
        assert_eq!(title_reply(&row, &[alt]), Some(101));
        assert_eq!(
            title_reply(&row, &[alt, (1, 2, 102, "Willie", "Willie")]),
            None
        );
        assert_eq!(title_reply(&row, &[(1, 2, 101, "Willy", "Willy")]), None);
        for name in [
            "2. Willy - Fictional Test Series (1994) Episode 1.mkv",
            "1. Willy - Another Series (1994) Episode 1.mkv",
            "1. Willy - Fictional Test Series (1994) Episode 2.mkv",
        ] {
            row.set_raw_filename(name.into());
            assert_eq!(title_reply(&row, &[alt]), None);
        }
        row.set_raw_filename(file.into());
        row.set_manual_match(true);
        assert_eq!(title_reply(&row, &[alt]), None);
    }

    #[test]
    fn same_number_in_distinct_series_cannot_claim_one_episode() {
        for provider in ["imdb", "tvdb", "tmdb"] {
            let mut claims = Claims::default();
            for n in [1, 2] {
                let mut row = duplicate("", "");
                let AxonCatalogRecord::TvSeriesEpisode {
                    series_imdb_id,
                    series_imdb_url,
                    series_tvdb_id,
                    series_tmdb_id,
                    ..
                } = &mut row
                else {
                    unreachable!()
                };
                match provider {
                    "imdb" => {
                        series_imdb_id.clear();
                        *series_imdb_url = omdb::imdb_title_url(&title_id(n));
                    }
                    "tvdb" => *series_tvdb_id = n.to_string(),
                    "tmdb" => *series_tmdb_id = n.to_string(),
                    _ => unreachable!(),
                }
                claims.observe(3, &row);
                assert_eq!(claims.consistent(3), n == 1, "{provider}");
            }
        }
    }

    #[test]
    fn a_saved_episode_slot_rejects_a_different_page_but_allows_an_equivalent_copy() {
        let mut first = duplicate("", "");
        let mut other = first.clone();
        assert!(first.set_episode_imdb_id(&title_id(2)));
        assert!(other.set_episode_imdb_id(&title_id(3)));
        let mut known = first.clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id, ..
        } = &mut known
        {
            episode_imdb_id.clear(); // The saved link alone still reserves the slot.
        }
        let mut copies = vec![("same", first.clone())];
        retain_consistent_matches(std::iter::once(&known), &mut copies, |_| None);
        assert_eq!(copies, [("same", first.clone())]);
        let mut conflict = vec![("other", other.clone())];
        retain_consistent_matches(std::iter::once(&known), &mut conflict, |_| None);
        assert!(conflict.is_empty());
        for reverse in [false, true] {
            let mut batch = vec![("first", first.clone()), ("other", other.clone())];
            if reverse {
                batch.reverse();
            }
            retain_consistent_matches(std::iter::empty(), &mut batch, |_| None);
            assert!(batch.is_empty());
        }
    }

    #[test]
    fn review_claims_cross_windows_and_disputed_series_pages_reserve_both_slots() {
        crate::Core::resources::worker_limit();
        let mut first = duplicate("0042", "");
        assert!(first.set_episode_imdb_id(&title_id(20)));
        let mut other = duplicate("", "");
        if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut other {
            *series_imdb_id = title_id(105);
        }
        assert!(other.set_episode_imdb_id(&title_id(21)));
        let mut disputed = duplicate("", "");
        assert!(disputed.set_episode_imdb_id(&title_id(22)));
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url, ..
        } = &mut disputed
        {
            *series_imdb_url = omdb::imdb_title_url(&title_id(105));
        }
        let mut unrelated = duplicate("", "42");
        if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut unrelated {
            *episode_number = 5;
        }
        assert!(unrelated.set_episode_imdb_id(&title_id(23)));
        let rows = || {
            (0..parallel::ROW_BATCH + 17)
                .map(|i| {
                    let row = match i % 3 {
                        0 => &first,
                        1 => &other,
                        _ => &unrelated,
                    };
                    (i, row.clone())
                })
                .collect::<Vec<_>>()
        };
        let mut proposed = rows();
        let size = proposed.len();
        retain_consistent_matches(std::iter::empty(), &mut proposed, |_| None);
        assert_eq!(proposed.len(), size);
        for reverse in [true, false] {
            let mut batch = rows();
            if reverse {
                batch.reverse();
            }
            retain_consistent_matches(std::iter::once(&disputed), &mut batch, |_| None);
            let mut expected = (2..size).step_by(3).collect::<Vec<_>>();
            if reverse {
                expected.reverse();
            }
            assert_eq!(batch.iter().map(|(i, _)| *i).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn one_native_episode_cannot_acquire_two_imdb_pages_in_either_order() {
        for (first, second) in [(1, 2), (2, 1)] {
            for (a, b) in [
                (duplicate("003", ""), duplicate("3", "")),
                (duplicate("", "003"), duplicate("", "3")),
            ] {
                let mut claims = Claims::default();
                claims.observe(first, &a);
                claims.observe(second, &b);
                claims.observe(first, &a);
                assert!(!claims.consistent(first));
                assert!(!claims.consistent(second));
            }
        }
        // Equal digits from different providers are unrelated.
        let mut claims = Claims::default();
        claims.observe(1, &duplicate("3", ""));
        claims.observe(2, &duplicate("", "3"));
        assert!(claims.consistent(1) && claims.consistent(2));
    }

    #[test]
    fn a_new_conflict_during_download_blocks_only_its_assignment_and_replay() {
        let mut library = AxonDirectoryCatalog::default();
        let mut pending = MissingRatings {
            now: 42,
            ..Default::default()
        };
        for (key, id) in [("conflict", 1), ("unrelated", 2)] {
            let row = duplicate(&id.to_string(), "");
            library.entries.insert(key.into(), row.clone());
            pending
                .changes
                .push((key.into(), row, title_id(id), "7.1".into()));
        }
        let mut added = duplicate("3", "");
        assert!(added.set_episode_imdb_id(&title_id(1)));
        added.set_title_imdb_rating("8.0");
        library.entries.insert("added".into(), added.clone());
        assert_eq!(apply_missing(&mut library, &pending), ["unrelated"]);
        assert_eq!(library.entries["added"], added);
        assert_eq!(library.entries["conflict"], duplicate("1", ""));
        assert_eq!(library.entries["unrelated"].details().imdb_rating, "7.1");
        let saved = library.clone();
        assert!(apply_missing(&mut library, &pending).is_empty());
        assert_eq!(saved, library);
    }

    #[test]
    fn rating_windows_share_late_claims_without_losing_user_edits_or_order() {
        let mut library = AxonDirectoryCatalog::default();
        let mut pending = MissingRatings {
            now: 42,
            ..Default::default()
        };
        let mut expected = Vec::new();
        let last = parallel::ROW_BATCH + 5;
        for i in 0..=last {
            let key = format!("file-{i}");
            let mut row = duplicate("", "");
            if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut row {
                *episode_number = i as u32 + 1;
            }
            // The very last file claims the same page as the first one.
            let id = title_id(if i == last { 1 } else { i as u64 + 1 });
            if i == 4 {
                assert!(row.set_episode_imdb_id(&id));
            }
            pending
                .changes
                .push((key.clone(), row.clone(), id, "7.1".into()));
            match i {
                1 => continue, // Removed during the search.
                2 => assert!(row.set_imdb_rated_unix_secs(63)),
                3 => {
                    row.set_watched(true);
                    row.set_shelf_genre("Drama".into());
                }
                _ => {}
            }
            if (3..last).contains(&i) {
                expected.push(key.clone());
            }
            library.entries.insert(key, row);
        }
        assert_eq!(apply_missing(&mut library, &pending), expected);
        for i in [0, last] {
            assert_eq!(library.entries[&format!("file-{i}")], pending.changes[i].1);
        }
        assert_eq!(library.entries["file-2"].imdb_rated_unix_secs(), 63);
        let edited = &library.entries["file-3"];
        assert!(edited.is_watched());
        assert_eq!(edited.shelf_genre(), "Drama");
        assert_eq!(edited.details().imdb_rating, "7.1");
        assert_eq!(library.entries["file-4"].details().imdb_rating, "7.1");
        assert!(apply_missing(&mut library, &pending).is_empty());
    }

    #[test]
    fn a_repair_that_no_longer_applies_cannot_claim_a_rating_page() {
        let mut catalogue = AxonDirectoryCatalog::default();
        let first = duplicate("10", "");
        let second = duplicate("11", "");
        catalogue.entries.insert("first".into(), first.clone());
        catalogue.entries.insert("second".into(), second.clone());
        // Both records already have a series. The proposed repair no longer
        // has a corresponding gap when the results reach the catalogue.
        let page = title_id(44);
        let changes = vec![
            ("first".into(), first.clone(), page.clone(), "7.4".into()),
            ("second".into(), second, page.clone(), "7.4".into()),
        ];
        let pending = MissingRatings {
            now: 42,
            changes,
            originals: BTreeMap::from([("first".into(), (first.clone(), None))]),
            ..Default::default()
        };
        assert_eq!(apply_missing(&mut catalogue, &pending), ["second"]);
        assert!(rating_id(&catalogue.entries["first"]).is_empty());
        assert_eq!(rating_id(&catalogue.entries["second"]), page);
    }

    #[test]
    fn a_missing_rating_survives_watched_and_shelf_edits_without_undoing_them() {
        for known in [false, true] {
            let id = title_id(44);
            let mut row = duplicate("42", "");
            if known {
                assert!(row.set_episode_imdb_id(&id));
            }
            let pending = MissingRatings {
                now: 42,
                numbering: NumberProofs::default(),
                originals: BTreeMap::new(),
                notes: RatingNotes::default(),
                changes: vec![("episode".into(), row.clone(), id.clone(), "7.4".into())],
            };
            for (watched, shelf) in [(true, ""), (false, "Drama"), (true, "Drama")] {
                let mut library = AxonDirectoryCatalog::default();
                let mut edited = row.clone();
                edited.set_watched(watched);
                edited.set_shelf_genre(shelf.to_owned());
                library.entries.insert("episode".into(), edited.clone());
                assert_eq!(apply_missing(&mut library, &pending), ["episode"]);
                if !known {
                    assert!(edited.set_episode_imdb_id(&id));
                    edited.set_imdb_listed_unix_secs(42);
                }
                edited.set_title_imdb_rating("7.4");
                edited.set_imdb_rated_unix_secs(42);
                assert_eq!(library.entries["episode"], edited);
                assert!(apply_missing(&mut library, &pending).is_empty());
            }
        }
    }

    #[test]
    fn opening_a_series_during_a_search_keeps_both_the_show_and_episode_updates() {
        for known in [false, true] {
            let mut row = duplicate("42", "");
            let id = title_id(44);
            if known {
                assert!(row.set_episode_imdb_id(&id));
            }
            let pending = MissingRatings {
                now: 42,
                numbering: NumberProofs::default(),
                originals: BTreeMap::new(),
                notes: RatingNotes::default(),
                changes: vec![("episode".into(), row.clone(), id.clone(), "7.4".into())],
            };
            for edit in ["plot", "rating", "poster", "all"] {
                let mut library = AxonDirectoryCatalog::default();
                let mut edited = row.clone();
                if edit == "plot" || edit == "all" {
                    edited.set_series_plot("The series overview.");
                }
                if edit == "rating" || edit == "all" {
                    edited.set_series_imdb_rating("8.6");
                }
                if edit == "poster" || edit == "all" {
                    edited.set_poster_url("https://example.org/poster.jpg".into());
                }
                library.entries.insert("episode".into(), edited.clone());
                assert_eq!(apply_missing(&mut library, &pending), ["episode"], "{edit}");
                if !known {
                    assert!(edited.set_episode_imdb_id(&id));
                    edited.set_imdb_listed_unix_secs(42);
                }
                edited.set_title_imdb_rating("7.4");
                edited.set_imdb_rated_unix_secs(42);
                assert_eq!(library.entries["episode"], edited);
            }
        }
    }

    #[test]
    fn watched_edits_cannot_mask_a_newer_rating_match_or_file() {
        let row = duplicate("42", "");
        let pending = MissingRatings {
            now: 42,
            numbering: NumberProofs::default(),
            originals: BTreeMap::new(),
            notes: RatingNotes::default(),
            changes: vec![("episode".into(), row.clone(), title_id(44), "7.4".into())],
        };
        for edit in ["score", "time", "match", "manual", "file"] {
            let mut edited = row.clone();
            edited.set_watched(true);
            edited.set_shelf_genre("Drama".to_owned());
            edited.set_series_plot("New series overview");
            edited.set_series_imdb_rating("8.6");
            match edit {
                "score" => {
                    edited.set_title_imdb_rating("8.3");
                }
                "time" => {
                    edited.set_imdb_rated_unix_secs(43);
                }
                "match" => assert!(edited.set_episode_imdb_id(&title_id(45))),
                "manual" => edited.set_manual_match(true),
                _ => {
                    let mut changed = *edited.fingerprint();
                    changed.size_bytes += 1;
                    edited.set_fingerprint(changed);
                }
            }
            let mut library = AxonDirectoryCatalog::default();
            library.entries.insert("episode".into(), edited.clone());
            assert!(apply_missing(&mut library, &pending).is_empty(), "{edit}");
            assert_eq!(library.entries["episode"], edited);
        }
    }

    fn copy_fixture(positions: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kinochest-copy-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let write = |file: &str, text: &str| {
            let mut gzip = flate2::write::GzEncoder::new(
                std::fs::File::create(dir.join(file)).unwrap(),
                flate2::Compression::fast(),
            );
            gzip.write_all(text.as_bytes()).unwrap();
            gzip.finish().unwrap();
        };
        write(
            EPISODES_FILE,
            &format!("tconst\tparentTconst\tseasonNumber\tepisodeNumber\n{positions}"),
        );
        write(
            BASICS,
            "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n\
            tt9000000002\ttvEpisode\tWind Over Glass\tWind Over Glass\t0\t2000\t\\N\t20\tDrama\n\
            tt9000000003\ttvEpisode\tFirst Day\tFirst Day\t0\t2000\t\\N\t20\tDrama\n\
            tt9000000004\ttvEpisode\tAnother Day\tAnother Day\t0\t2000\t\\N\t20\tDrama\n",
        );
        write(
            RATINGS_FILE,
            "tconst\taverageRating\tnumVotes\ntt9000000002\t7.4\t12\n",
        );
        dir
    }

    const TWO_SEASONS: &str = "tt9000000003\ttt9000000001\t1\t1\n\
        tt9000000002\ttt9000000001\t2\t1\n";

    fn named_copy(absolute: bool) -> AxonCatalogRecord {
        let mut row = duplicate("", "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_number,
            ..
        } = &mut row
        {
            *season_number = (!absolute).then_some(2);
            *episode_number = if absolute { 2 } else { 1 };
        }
        row
    }

    #[test]
    fn requested_titles_combine_seasons_without_expanding_saved_pages_or_specials() {
        let row = named_copy(false);
        let listings = Listings::from([(
            9,
            SeriesListing {
                rows: vec![(0, 1, 20), (1, 1, 21), (2, 1, 22), (2, 2, 23)],
                ..Default::default()
            },
        )]);
        let query = |season, id, number_only| Request {
            key: "episode",
            record: &row,
            parent: Some(9),
            id,
            season,
            number_only,
            title: Cow::Borrowed("Wind Over Glass"),
        };
        let mut requests = vec![
            query(Some(0), Some(20), None),
            query(Some(1), None, Some(1)),
            query(Some(2), None, None),
            query(Some(2), None, None),
        ];
        let mut needed = HashSet::from([99]);
        include_requested_titles(&requests, &listings, &mut needed);
        assert_eq!(needed, HashSet::from([22, 23, 99]));
        requests.push(query(None, None, None));
        include_requested_titles(&requests, &listings, &mut needed);
        assert_eq!(needed, HashSet::from([21, 22, 23, 99]));
        requests.push(query(Some(0), None, None));
        include_requested_titles(&requests, &listings, &mut needed);
        assert_eq!(needed, HashSet::from([20, 21, 22, 23, 99]));
    }

    #[test]
    fn parallel_title_checks_keep_copy_order_and_recheck_live_scores() {
        crate::Core::resources::worker_limit();
        let dir = copy_fixture(TWO_SEASONS);
        let mut library = AxonDirectoryCatalog::default();
        let mut expected = Vec::new();
        for i in 0..263 {
            let key = format!("copy-{i:03}");
            library.entries.insert(key.clone(), named_copy(i % 2 == 0));
            if i != 128 {
                expected.push(key);
            }
        }
        let found = find_missing_in(&library, 10, &AtomicBool::new(false), &dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(found.changes.len(), 263);
        library
            .entries
            .get_mut("copy-128")
            .unwrap()
            .set_title_imdb_rating("8.3");
        assert_eq!(apply_missing(&mut library, &found), expected);
        assert_eq!(library.entries["copy-128"].details().imdb_rating, "8.3");
        for key in expected {
            assert_eq!(library.entries[&key].details().imdb_rating, "7.4");
        }
    }

    #[test]
    fn named_copies_can_share_a_page_across_two_verified_numbering_systems() {
        let dir = copy_fixture(TWO_SEASONS);
        for absolute in [true, false] {
            for other in ["named", "number", "saved"] {
                let mut library = AxonDirectoryCatalog::default();
                let mut second = named_copy(!absolute);
                if other == "number" {
                    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut second {
                        *episode_name = "Episode".into();
                    }
                } else if other == "saved" {
                    assert!(second.set_episode_imdb_id("tt9000000002"));
                    second.set_title_imdb_rating("8.0");
                }
                library.entries.insert("a".into(), named_copy(absolute));
                library.entries.insert("b".into(), second.clone());
                let found = find_missing_in(&library, 10, &AtomicBool::new(false), &dir).unwrap();
                library.entries.get_mut("a").unwrap().set_watched(true);
                let saved = apply_missing(&mut library, &found);
                assert!(library.entries["a"].is_watched());
                assert_eq!(library.entries["a"].details().imdb_rating, "7.4", "{other}");
                assert_eq!(library.entries["a"].title_imdb_id(), "tt9000000002");
                assert_eq!(
                    library.entries["a"].episode_numbers(),
                    named_copy(absolute).episode_numbers()
                );
                if other == "saved" {
                    assert_eq!(saved, ["a"]);
                    assert_eq!(library.entries["b"], second);
                } else {
                    assert_eq!(saved, ["a", "b"]);
                    assert_eq!(library.entries["b"].title_imdb_id(), "tt9000000002");
                    assert_eq!(library.entries["b"].details().imdb_rating, "7.4");
                }
                assert!(apply_missing(&mut library, &found).is_empty());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn named_copies_recheck_the_other_slot_after_a_late_hidden_match() {
        let dir = copy_fixture(TWO_SEASONS);
        for absolute in [true, false] {
            let mut library = AxonDirectoryCatalog::default();
            library
                .entries
                .insert("visible".into(), named_copy(absolute));
            let found = find_missing_in(&library, 10, &AtomicBool::new(false), &dir).unwrap();
            let mut other = named_copy(!absolute);
            assert!(other.set_episode_imdb_id("tt9000000004"));
            let hidden = BTreeMap::from([("hidden".into(), other)]);
            let before = library.clone();
            assert!(apply_missing_with_hidden(&mut library, &hidden, &found).is_empty());
            assert_eq!(library, before);
            assert_eq!(apply_missing(&mut library, &found), ["visible"]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn named_copies_never_bridge_a_disputed_boundary_wrong_position_or_native_order() {
        for case in ["boundary", "wrong position", "provider"] {
            let mut rows = TWO_SEASONS.to_owned();
            let mut second = named_copy(true);
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_number,
                episode_tvdb_id,
                ..
            } = &mut second
            {
                match case {
                    "boundary" => rows.push_str("tt9000000004\ttt9000000001\t1\t1\n"),
                    "wrong position" => *episode_number = 1,
                    _ => *episode_tvdb_id = "42".into(),
                }
            }
            let dir = copy_fixture(&rows);
            std::fs::remove_file(dir.join(RATINGS_FILE)).unwrap();
            let mut library = AxonDirectoryCatalog::default();
            library.entries.insert("a".into(), named_copy(false));
            library.entries.insert("b".into(), second);
            let found = find_missing_in(&library, 10, &AtomicBool::new(false), &dir).unwrap();
            assert!(apply_missing(&mut library, &found).is_empty(), "{case}");
            for (key, row) in &library.entries {
                assert_eq!(found.notes().reason(key, row), Some(CONFLICT), "{case}");
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn same_position_accepts_equivalent_copies_but_rejects_conflicting_provider_ids() {
        let dir = copy_fixture("tt9000000002\ttt9000000001\t1\t4\n");
        for (tvdb, tmdb, expected) in [
            ("00017", " 31 ", 3),
            ("0", "", 3),
            ("18", "31", 0),
            ("17", "32", 0),
        ] {
            let mut library = AxonDirectoryCatalog::default();
            library.entries.insert("a".into(), duplicate("17", "31"));
            library.entries.insert("b".into(), duplicate(tvdb, tmdb));
            library.entries.insert("c".into(), duplicate("", "0"));
            let found = find_missing_in(&library, 10, &AtomicBool::new(false), &dir).unwrap();
            assert_eq!(apply_missing(&mut library, &found).len(), expected);
            for record in library.entries.values() {
                assert_eq!(
                    record.title_imdb_id(),
                    if expected == 0 { "" } else { "tt9000000002" }
                );
                assert_eq!(
                    record.details().imdb_rating,
                    if expected == 0 { "" } else { "7.4" }
                );
            }
        }
        // A prior rated entry can also veto a conflicting new assignment.
        let mut library = AxonDirectoryCatalog::default();
        let mut prior = duplicate("42", "");
        assert!(prior.set_episode_imdb_id("tt9000000002"));
        prior.set_title_imdb_rating("8.0");
        library.entries.insert("prior".into(), prior);
        library.entries.insert("other".into(), duplicate("43", ""));
        // A vetoed assignment is the only candidate. Even a missing ratings
        // file must not turn the search into a download failure.
        std::fs::remove_file(dir.join(RATINGS_FILE)).unwrap();
        let found = find_missing_in(&library, 10, &AtomicBool::new(false), &dir).unwrap();
        assert!(apply_missing(&mut library, &found).is_empty());
        assert_eq!(library.entries["prior"].details().imdb_rating, "8.0");
        assert_eq!(library.entries["other"].title_imdb_id(), "");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
