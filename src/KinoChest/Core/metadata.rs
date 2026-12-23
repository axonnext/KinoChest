//! What the open library still lacks from IMDb, TMDB and OMDb, found in one ordered pass, and a
//! series' plot and rating once they arrive.
use crate::Core::{
    collections, imdb_data, lookup::SeriesFound, models::AxonDirectoryCatalog, parallel, scores,
};

/// Only eligibility flags cross the worker boundary. Credentials and the
/// decision to start a request stay with the coordinating thread.
#[derive(Clone, Copy, Default)]
pub(crate) struct MetadataChecks {
    pub(crate) ratings: bool,
    pub(crate) collections: bool,
    pub(crate) scores: bool,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct MetadataPlan {
    pub(crate) ratings: imdb_data::Wanted,
    pub(crate) collections: Vec<collections::Asked>,
    pub(crate) scores: Vec<scores::Asked>,
}

impl MetadataChecks {
    pub(crate) fn plan(self, catalog: &AxonDirectoryCatalog, now: u64) -> MetadataPlan {
        // All three services use zero as the "never checked" sentinel.
        if now == 0 || !(self.ratings || self.collections || self.scores) {
            return MetadataPlan::default();
        }
        let mut daily = imdb_data::DailyTargets::default();
        let mut collections = Vec::new();
        let mut scores = Vec::new();
        parallel::select(
            catalog.entries.iter(),
            256,
            |(key, row)| {
                let rating = if self.ratings {
                    imdb_data::daily_target(key, row, now)
                } else {
                    None
                };
                let collection = if self.collections {
                    collections::target(key, row, now)
                } else {
                    None
                };
                let score = if self.scores {
                    scores::target(key, row, now)
                } else {
                    None
                };
                (rating.is_some() || collection.is_some() || score.is_some())
                    .then_some((rating, collection, score))
            },
            |(rating, collection, score)| {
                daily.push(rating);
                collections.extend(collection);
                scores.extend(score);
            },
        );
        MetadataPlan {
            ratings: daily.finish(),
            collections,
            scores,
        }
    }
}

/// Only a confirmed provider link authorises filling the series details.
/// A display-only grouping is insufficient. An IMDb rating or plot that
/// arrived while the request was running takes precedence.
pub(crate) fn fill_series_gaps(
    catalog: &mut AxonDirectoryCatalog,
    group: &str,
    found: &SeriesFound,
) -> (Vec<String>, bool) {
    let has_rating = !scores::imdb_label(&found.imdb_rating).is_empty();
    if !has_rating && found.plot.is_empty() {
        return (Vec::new(), false);
    }
    let mut candidates = Vec::new();
    parallel::select(
        catalog.entries.iter(),
        128,
        |(key, record)| {
            record.episode_numbers()?;
            let plot = !found.plot.is_empty() && record.series_plot().is_empty();
            let rating = has_rating && scores::imdb_label(record.series_imdb_rating()).is_empty();
            ((plot || rating)
                && catalog.series_links.identity_key(record).as_deref() == Some(group))
            .then(|| (key.clone(), plot, rating))
        },
        |item| candidates.push(item),
    );
    let mut changed = Vec::with_capacity(candidates.len());
    let mut rating_changed = false;
    for (key, plot, rating) in candidates {
        let row = catalog
            .entries
            .get_mut(&key)
            .expect("selected series entry");
        let rated = rating && row.set_series_imdb_rating(&found.imdb_rating);
        rating_changed |= rated;
        let described = plot && row.set_series_plot(&found.plot);
        if rated || described {
            changed.push(key);
        }
    }
    (changed, rating_changed)
}
