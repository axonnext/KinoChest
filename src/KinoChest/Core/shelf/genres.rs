//! The one genre each title is shelved under, and the shelves offered for it.
use super::*;

/// Genres from most to least specific. A title goes on the shelf of its most specific genre:
/// The Matrix ("Action, Sci-Fi") is science fiction first and an action film second, so it goes
/// on Sci-Fi. Formats (documentary, reality TV, animation) and settings or styles (horror, sci-fi,
/// western, war) say more about a title than its pace or mood (action, comedy, thriller, drama),
/// which so many titles share. Genres missing from this list rank after all of these, in the
/// order OMDb gave them.
pub(super) const SPECIFICITY: &[&str] = &[
    "Documentary",
    "Reality-TV",
    "Game-Show",
    "Talk-Show",
    "News",
    "Animation",
    "Horror",
    "Sci-Fi",
    "Fantasy",
    "Western",
    "War",
    "Musical",
    "Music",
    "Sport",
    "Family",
    "Film-Noir",
    "Biography",
    "History",
    "Action",
    "Comedy",
    "Thriller",
    "Crime",
    "Mystery",
    "Romance",
    "Adventure",
    "Drama",
    "Short",
    "Adult",
];

/// Use the same comparison as search and shelf grouping for custom genre names too.
pub(crate) fn same_genre(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        left.eq_ignore_ascii_case(right)
    } else {
        search_key(left) == search_key(right)
    }
}

fn rank_of(genre: &str) -> Option<usize> {
    SPECIFICITY
        .iter()
        .position(|known| known.eq_ignore_ascii_case(genre))
}

/// The usual spelling of a genre (`sci-fi` → `Sci-Fi`); unknown genres keep their own.
fn canonical_name(genre: &str) -> String {
    let genre = genre.trim();
    if genre.eq_ignore_ascii_case(UNSORTED_SHELF) {
        return UNSORTED_SHELF.to_string();
    }
    rank_of(genre)
        .map(|rank| SPECIFICITY[rank].to_string())
        .unwrap_or_else(|| genre.to_string())
}

/// The shelf for a title with these genres (in OMDb's order): its most specific genre, or `None`
/// when it has none.
pub fn shelf_for_genres(genres: &[&str]) -> Option<String> {
    genres
        .iter()
        .map(|genre| genre.trim())
        .filter(|genre| !genre.is_empty())
        .enumerate()
        .min_by_key(|(index, genre)| rank_of(genre).unwrap_or(SPECIFICITY.len() + index))
        .map(|(_, genre)| canonical_name(genre))
}

/// The shelf a movie (or a single episode) goes on: the user's choice if any, else its most
/// specific genre, else [`UNSORTED_SHELF`].
pub fn shelf_of(record: &AxonCatalogRecord) -> String {
    let chosen = record.shelf_genre().trim();
    if !chosen.is_empty() {
        return canonical_name(chosen);
    }
    shelf_for_genres(&record.genres()).unwrap_or_else(|| UNSORTED_SHELF.to_string())
}

/// The shelf, chooser and repair pass should all use the regular episodes.
/// A series containing only extras can still have a shelf of its own.
#[derive(Default)]
pub(crate) struct SeriesGenres<'a> {
    pub(super) genres: Vec<&'a str>,
    previous_genres: Option<&'a str>,
    choice: &'a str,
    regular: bool,
}

impl<'a> SeriesGenres<'a> {
    pub(super) fn include(
        &mut self,
        row: &'a AxonCatalogRecord,
        extra: bool,
        include_options: bool,
    ) {
        if extra && self.regular {
            return;
        }
        if !extra && !self.regular {
            self.regular = true;
            self.genres.clear();
            self.previous_genres = None;
            self.choice = "";
        }
        if self.choice.is_empty() {
            self.choice = row.shelf_genre().trim();
        }
        if !include_options && !self.choice.is_empty() {
            return;
        }
        // Consecutive episodes often carry identical provider text. Check
        // each manual shelf above, even when the genres have not changed.
        let text = row.details().genre.as_str();
        if self.previous_genres == Some(text) {
            return;
        }
        self.previous_genres = Some(text);
        for genre in scores::genre_names(text) {
            if !self.genres.iter().any(|g| same_genre(g, genre)) {
                self.genres.push(genre);
            }
        }
    }

    pub(crate) fn shelf(&self) -> String {
        if self.choice.is_empty() {
            automatic_shelf(&self.genres)
        } else {
            canonical_name(self.choice)
        }
    }

    pub(crate) fn info_choices(&self) -> (ShelfChoices, Option<&'a str>) {
        (
            shelf_choices(&self.genres, self.choice),
            self.genres.first().copied(),
        )
    }
}

fn series_genre_data<'a>(
    episodes: &[(&String, &'a AxonCatalogRecord)],
    include_options: bool,
) -> SeriesGenres<'a> {
    let mut genres = SeriesGenres::default();
    parallel::project(
        episodes.iter().copied(),
        128,
        |(key, row)| (row, series_extra(key)),
        |(row, extra)| genres.include(row, extra, include_options),
    );
    genres
}

#[cfg(test)]
pub fn series_shelf(episodes: &[(&String, &AxonCatalogRecord)]) -> String {
    series_genre_data(episodes, false).shelf()
}

/// Every standard shelf name, alphabetically (for the shelf chooser).
pub fn standard_shelves() -> Vec<&'static str> {
    let mut names = SPECIFICITY.to_vec();
    names.sort_unstable();
    names
}

/// The shelf a title's genres give it (ignoring any choice the user made).
pub fn automatic_shelf(genres: &[&str]) -> String {
    shelf_for_genres(genres).unwrap_or_else(|| UNSORTED_SHELF.to_string())
}

#[cfg(test)]
pub(super) fn series_genres(episodes: &[AxonCatalogRecord]) -> Vec<&str> {
    let key = "episode.mkv".to_string();
    let rows: Vec<_> = episodes.iter().map(|episode| (&key, episode)).collect();
    series_genre_data(&rows, true).genres
}

/// The shelf chooser's entries for one title. Entry 0 is "Automatic" (the value is empty); then
/// the title's own genres, which are the likely picks; then every other standard shelf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShelfChoices {
    pub labels: Vec<String>,
    /// The `shelf_genre` value each entry stands for.
    pub values: Vec<String>,
    /// The entry for the current choice.
    pub selected: usize,
}

pub fn shelf_choices(genres: &[&str], chosen: &str) -> ShelfChoices {
    let mut choices = ShelfChoices {
        labels: vec![format!("Automatic ({})", automatic_shelf(genres))],
        values: vec![String::new()],
        selected: 0,
    };
    fn add(choices: &mut ShelfChoices, name: String) -> usize {
        if let Some(index) = choices
            .values
            .iter()
            .skip(1)
            .position(|v| same_genre(v, &name))
        {
            return index + 1;
        }
        choices.labels.push(name.clone());
        choices.values.push(name);
        choices.values.len() - 1
    }
    for genre in genres {
        add(&mut choices, canonical_name(genre));
    }
    for name in standard_shelves() {
        add(&mut choices, name.to_string());
    }
    let chosen = chosen.trim();
    if !chosen.is_empty() {
        // A shelf that is in neither list (chosen by hand in the file) is offered as it is.
        choices.selected = add(&mut choices, canonical_name(chosen));
    }
    choices
}

/// The shelf chooser for a whole series (by group key). `None` when no episode is left.
pub fn choices_for_series(catalog: &AxonDirectoryCatalog, group_key: &str) -> Option<ShelfChoices> {
    let episodes = series_episodes(catalog, group_key);
    choices_for_episodes(&episodes)
}

/// Reuse the series page's episodes when it has already collected them.
pub(crate) fn choices_for_episodes(
    episodes: &[(&String, &AxonCatalogRecord)],
) -> Option<ShelfChoices> {
    series_info_choices(episodes).map(|(choices, _)| choices)
}

/// The Automatic label uses the most specific genre, while Series Info shows the
/// provider's first one. Both must come from the same set of episodes.
pub(crate) fn series_info_choices<'a>(
    episodes: &[(&String, &'a AxonCatalogRecord)],
) -> Option<(ShelfChoices, Option<&'a str>)> {
    if episodes.is_empty() {
        return None;
    }
    Some(series_genre_data(episodes, true).info_choices())
}

/// The shelf chooser shown with one entry: a movie's own, or for an episode its series' (a
/// series stands on one shelf, so the choice moves all of it). `None` when the entry is gone.
pub fn choices_for_record(
    catalog: &AxonDirectoryCatalog,
    record_key: &str,
) -> Option<ShelfChoices> {
    let record = catalog.entries.get(record_key)?;
    match catalog.series_links.key(record) {
        None => Some(shelf_choices(&record.genres(), record.shelf_genre())),
        Some(group) => choices_for_series(catalog, &group),
    }
}

/// Puts a title on a shelf (`value` empty = automatic, by genre): a movie on its own, a series
/// (named by group key, or by any of its episodes' record keys) with every episode. Returns
/// whether anything changed.
pub fn choose_shelf(
    catalog: &mut AxonDirectoryCatalog,
    target: CoverTarget<'_>,
    value: &str,
) -> bool {
    let value = value.trim();
    let group = match target {
        CoverTarget::Movie(record_key) => match catalog.entries.get_mut(record_key) {
            None => return false,
            Some(record) => match catalog.series_links.key(record) {
                Some(group) => group,
                None => {
                    if record.shelf_genre() == value {
                        return false;
                    }
                    record.set_shelf_genre(value.to_string());
                    return true;
                }
            },
        },
        CoverTarget::Series(group) => group.to_string(),
    };
    let members = series_member_keys(&catalog.entries, &catalog.series_links, &group);
    apply_series_shelf(&mut catalog.entries, &members, value)
}

/// Catalogue mutations stay on the owner. The worker selection has
/// already compared each series ID, including provider and folder aliases.
pub(crate) fn apply_series_shelf(
    entries: &mut BTreeMap<String, AxonCatalogRecord>,
    members: &[String],
    value: &str,
) -> bool {
    let value = value.trim();
    let mut changed = false;
    for key in members {
        if let Some(record) = entries.get_mut(key)
            && record.shelf_genre() != value
        {
            record.set_shelf_genre(value.to_owned());
            changed = true;
        }
    }
    changed
}

/// Choose a spelling from the titles in this particular view, independent of their order.
pub(super) fn genre_bucket<'a, T>((label, bucket): &'a mut (String, T), name: &str) -> &'a mut T {
    if label.is_empty() || name < label.as_str() {
        name.clone_into(label);
    }
    bucket
}

/// Keep provider punctuation and spacing except when an AXON record includes
/// a missing-value marker. In that case use the same genres as the chooser.
pub(crate) fn genre_text(record: &AxonCatalogRecord) -> std::borrow::Cow<'_, str> {
    let text = &record.details().genre;
    if text.split(',').any(scores::genre_placeholder) {
        record.genres().join(", ").into()
    } else {
        text.as_str().into()
    }
}
