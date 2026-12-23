//! The order of covers. A series of movies stays together, in release order.
use super::*;

/// Keep references only for films with a possible series. The full catalogue
/// is needed for these decisions, even when a filter hides some of the parts.
pub(super) struct MovieMember<'a> {
    key: &'a str,
    record: &'a AxonCatalogRecord,
    collection: Option<u64>,
    file: Option<(String, u32)>,
}

impl<'a> MovieMember<'a> {
    pub(super) fn of(key: &'a str, record: &'a AxonCatalogRecord) -> Option<Self> {
        // A placeholder or a malformed stored ID must not turn unrelated films
        // into a single collection, hiding all but one from Surprise Me.
        let collection = models::native_id(record.collection_tmdb_id());
        let file = release_name::numbered_name(record.raw_filename()).map(|(name, part)| {
            let folder = key.rsplit_once('/').map_or("", |(folder, _)| folder);
            // Keep the directory exact, even if two folder names look alike.
            let name = search_key(&name);
            (format!("file:{folder}/{name}"), part)
        });
        (collection.is_some() || file.is_some()).then_some(Self {
            key,
            record,
            collection,
            file,
        })
    }
}

/// Collection, part and source row. Surprise Me can inspect even the hidden
/// members directly without having to walk the catalogue again.
pub(crate) type MovieOrder<'a> = HashMap<&'a str, (String, Option<u32>, &'a AxonCatalogRecord)>;

#[cfg(test)]
pub(crate) fn movie_order(catalog: &AxonDirectoryCatalog) -> MovieOrder<'_> {
    project_titles(
        catalog,
        "",
        &Scope::AllMovies {
            filter: BrowseFilter::Any,
        },
        TitleView::Shelf,
        true,
    )
    .order
}

/// Resolve movie membership across the library before splitting into shelves.
/// A fully numbered TMDB collection can span folders. Local series still take precedence
/// when a folder mixes collections, numbering restarts or part numbers are incomplete.
/// The visible titles determine where a collection sits alphabetically on each shelf.
/// The visible candidates come first. Only Surprise Me requests a result
/// for every member, so a hidden film can be chosen from a visible series.
pub(super) fn resolve_order(movies: Vec<MovieMember<'_>>, requested: usize) -> MovieOrder<'_> {
    let mut numbered = HashMap::<&str, (usize, Option<u64>)>::new();
    let mut positions = HashSet::new();
    let mut prefer_local = HashSet::new();
    let mut by_year = HashSet::new();
    for MovieMember {
        collection, file, ..
    } in &movies
    {
        if let Some((series, part)) = file {
            let (count, first) = numbered.entry(series).or_insert((0, *collection));
            *count += 1;
            if *first != *collection {
                // Keep the entire local series together, including any unmatched parts.
                prefer_local.extend([*first, *collection].into_iter().flatten());
            }
            if let Some(id) = *collection
                && !positions.insert((id, *part))
            {
                prefer_local.insert(id);
            }
        } else if let Some(id) = *collection {
            by_year.insert(id);
        }
    }
    // The rules above use every candidate. Workers can now resolve the
    // requested rows independently, without inserting hidden sort keys.
    let mut order = HashMap::new();
    parallel::select(
        movies[..requested].iter(),
        128,
        |member| {
            let (series, part) = if let Some((series, part)) = &member.file
                && numbered[series.as_str()].0 >= 2
                && member
                    .collection
                    .is_none_or(|id| by_year.contains(&id) || prefer_local.contains(&id))
            {
                (series.clone(), Some(*part))
            } else {
                let id = member.collection?;
                let part = member
                    .file
                    .as_ref()
                    .map(|(_, n)| *n)
                    .filter(|_| !by_year.contains(&id));
                (id.to_string(), part)
            };
            Some((member.key, (series, part, member.record)))
        },
        |(key, position)| {
            order.insert(key, position);
        },
    );
    order
}

/// A movie or a series as a sort reads it: its series of movies (see [`resolve_order`]; empty
/// for none, and for a series), its lowercased title, its year, the number its file name ends
/// with (see [`release_name::series_number`]; `None` for a series), and its rating.
#[derive(Debug, Clone, Copy)]
pub struct SortItem<'a> {
    pub series: &'a str,
    pub title: &'a str,
    pub year: u32,
    pub part: Option<u32>,
    pub rating: f32,
}

/// Where a sort by title puts a series of movies, and how it orders the series' movies (see
/// [`series_places`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesPlace {
    /// The lowercased title of its alphabetically first movie: the series sits where that title
    /// would.
    pub first: String,
    /// The year its first movie came out, which orders it among titles alike.
    pub began: u32,
}

/// Where a sort by title puts each series of movies (by its TMDB collection's ID) among the
/// movies sorted together (see [`SeriesPlace`]). A movie of no series goes by its own title and
/// year.
pub fn series_places<'a>(
    movies: impl IntoIterator<Item = SortItem<'a>>,
) -> HashMap<String, SeriesPlace> {
    let mut places: HashMap<String, SeriesPlace> = HashMap::new();
    for movie in movies {
        if movie.series.is_empty() {
            continue;
        }
        match places.get_mut(movie.series) {
            Some(place) => {
                if movie.title < place.first.as_str() {
                    place.first = movie.title.to_string();
                }
                place.began = place.began.min(movie.year);
            }
            None => {
                places.insert(
                    movie.series.to_string(),
                    SeriesPlace {
                        first: movie.title.to_string(),
                        began: movie.year,
                    },
                );
            }
        }
    }
    places
}

/// A movie or a series as a sort orders it: where a sort by title puts it (its series' place,
/// see [`series_places`], or its own lowercased title), the year its series began (its own year
/// when in none), its series of movies (empty for none), its file name's number when its series
/// is numbered (else `None`), its lowercased title, its year, and its rating.
#[derive(Debug, Clone, Copy)]
pub struct SortPlace<'a> {
    pub place: &'a str,
    pub began: u32,
    pub series: &'a str,
    pub part: Option<u32>,
    pub title: &'a str,
    pub year: u32,
    pub rating: f32,
}

impl<'a> SortPlace<'a> {
    /// A title's place: its series' (from `places`), else its own title and year.
    pub fn of(places: &'a HashMap<String, SeriesPlace>, item: SortItem<'a>) -> Self {
        let (place, began, part) = match places.get(item.series) {
            Some(series) => (series.first.as_str(), series.began, item.part),
            None => (item.title, item.year, None),
        };
        Self {
            place,
            began,
            series: item.series,
            part,
            title: item.title,
            year: item.year,
            rating: item.rating,
        }
    }
}

/// The order a sort puts two titles in. By title (A to Z, or Z to A), a series of movies sits
/// where its first title alphabetically would, its movies together in release order, oldest
/// first either way, or in the order of the numbers their file names end with when every one of
/// them has one (`StarWars.1.mkv`, `StarWars.Part1.mkv`); titles alike go in release order too
/// (a series by the year it began). By year, or by rating, as chosen, then by title.
pub fn compare_places(sort: SortMode, a: &SortPlace, b: &SortPlace) -> Ordering {
    let by_title = |x: &SortPlace, y: &SortPlace| x.title.cmp(y.title);
    let rating = |value: f32| {
        if (1.0..=10.0).contains(&value) {
            value
        } else {
            0.0
        }
    };
    let release_order = |x: &SortPlace, y: &SortPlace| {
        x.began
            .cmp(&y.began)
            .then_with(|| x.series.cmp(y.series))
            .then_with(|| x.part.cmp(&y.part))
            .then_with(|| x.year.cmp(&y.year))
            .then_with(|| by_title(x, y))
    };
    match sort {
        SortMode::TitleAsc => a.place.cmp(b.place).then_with(|| release_order(a, b)),
        SortMode::TitleDesc => b.place.cmp(a.place).then_with(|| release_order(a, b)),
        SortMode::YearNewest => b.year.cmp(&a.year).then_with(|| by_title(a, b)),
        SortMode::YearOldest => a.year.cmp(&b.year).then_with(|| by_title(a, b)),
        SortMode::RatingHigh => rating(b.rating)
            .total_cmp(&rating(a.rating))
            .then_with(|| by_title(a, b)),
    }
}

pub(super) fn compare_covers(
    sort: SortMode,
    places: &HashMap<String, SeriesPlace>,
    a: &Cover,
    b: &Cover,
) -> Ordering {
    compare_places(
        sort,
        &SortPlace::of(places, a.sort_item()),
        &SortPlace::of(places, b.sort_item()),
    )
    .then_with(|| a.key.cmp(&b.key))
}
