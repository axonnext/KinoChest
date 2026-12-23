//! Catalogue records made from a reply, or from the file alone.
use super::*;

pub(crate) fn imdb_title_url(imdb_id: &str) -> String {
    if imdb_id.is_empty() {
        String::new()
    } else {
        format!("https://www.imdb.com/title/{imdb_id}/")
    }
}

/// OMDb occasionally returns the requested series itself for an unknown episode.
pub(super) fn is_the_series(reply: &OmdbTitleResponse, series_imdb_id: &str) -> bool {
    (reply.media_type.is_none() || reply.has_type("series"))
        && reply
            .imdb_id
            .as_deref()
            .is_some_and(|id| id.trim().eq_ignore_ascii_case(series_imdb_id))
}

pub(super) fn details_from(response: &OmdbTitleResponse) -> ExtendedDetails {
    ExtendedDetails {
        imdb_rating: response.imdb_score(),
        runtime: clean_omdb_field(response.runtime.clone()),
        genre: clean_omdb_field(response.genre.clone()),
        director: clean_omdb_field(response.director.clone()),
        plot: clean_omdb_field(response.plot.clone()),
        poster_url: clean_omdb_field(response.poster.clone()),
        rotten_tomatoes: response.rotten_tomatoes(),
        metacritic: response.metacritic(),
    }
}

/// Extracts a canonical IMDb title ID (`tt` + 7–10 digits) from user input, accepting bare IDs and
/// pasted IMDb URLs such as `https://www.imdb.com/title/tt0133093/?ref_=x`.
pub fn normalize_imdb_id(input: &str) -> Option<String> {
    let lower = input.trim().to_ascii_lowercase();
    // A referral parameter or fragment can name a different title.
    let lower = lower.split(['?', '#']).next().unwrap_or_default();
    // Links must actually identify a title. Continue accepting plain text
    // containing one unambiguous ID and ignore referral parameters.
    let page = if lower.contains('/') {
        let address = if lower.contains("://") {
            lower.to_owned()
        } else {
            format!("https://{lower}")
        };
        let url = reqwest::Url::parse(&address).ok()?;
        let host = url.host_str()?;
        if !matches!(url.scheme(), "http" | "https")
            || !(host == "imdb.com" || host.ends_with(".imdb.com"))
        {
            return None;
        }
        let mut path = url.path_segments()?;
        if path.next()? != "title" {
            return None;
        }
        let id = path.next()?;
        if !imdb_data::valid_title_id(id) {
            return None;
        }
        Some(id.to_owned())
    } else {
        None
    };
    let bytes = lower.as_bytes();
    let mut start = 0;
    let mut found = None;
    while let Some(pos) = lower[start..].find("tt") {
        let digits_start = start + pos + 2;
        let digits_len = bytes[digits_start..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let preceded_ok = !lower[..start + pos].ends_with(char::is_alphanumeric);
        let followed_ok = !lower[digits_start + digits_len..].starts_with(char::is_alphanumeric);
        if preceded_ok && followed_ok && (7..=10).contains(&digits_len) {
            let candidate = &lower[digits_start - 2..digits_start + digits_len];
            if imdb_data::valid_title_id(candidate) {
                if found.is_some_and(|previous| previous != candidate) {
                    return None;
                }
                found = Some(candidate);
            }
        }
        start = digits_start;
    }
    found
        .filter(|id| page.as_deref().is_none_or(|page| page == *id))
        .map(str::to_owned)
}

/// Provider ID fields must contain a bare IMDb title ID, unlike pasted user input.
pub(crate) fn provider_imdb_id(value: &str) -> Option<String> {
    let id = value.trim();
    normalize_imdb_id(id).filter(|normalized| normalized.eq_ignore_ascii_case(id))
}

pub(super) fn calendar_year(value: &str) -> bool {
    value.len() == 4 && value.bytes().all(|c| c.is_ascii_digit()) && !value.starts_with('0')
}

fn provider_year(raw: Option<&str>) -> Option<&str> {
    omdb_value(raw).filter(|value| {
        let start = value
            .split(['-', '–', '—'])
            .next()
            .unwrap_or_default()
            .trim();
        calendar_year(start)
    })
}

/// Formats the inner TV series year string per user rules:
/// - Single season: `year` -> renders as `<tvshowName> (year):`
/// - Multi-season finished: `startYear - endYear` -> renders as `<tvshowName> (year - year):`
/// - Multi-season ongoing: `startYear - Present`
///
/// For multi-season shows, and when OMDb does not report a season count (`totalSeasons: "N/A"`),
/// the shape of the year string decides: a closed range stays a range, an open range (`2022–`)
/// is ongoing, and a single year (all seasons in one year) stays a single year.
pub fn format_tv_series_years(raw_year: &str, total_seasons: Option<u32>) -> String {
    let normalized = raw_year.replace(['\u{2013}', '\u{2014}'], "-");
    let mut parts = normalized.split('-').map(str::trim);
    let start = parts.next().unwrap_or_default();
    if !calendar_year(start) {
        return "Unknown".into();
    }
    if total_seasons.is_some_and(|n| n <= 1) {
        return start.into();
    }
    match (parts.next(), parts.next()) {
        (Some("" | "Present"), None) => format!("{start} - Present"),
        (Some(end), None) if calendar_year(end) && end > start => format!("{start} - {end}"),
        _ => start.into(),
    }
}

/// File facts every record carries, gathered once per file.
#[derive(Debug, Clone)]
pub struct FileFacts {
    pub raw_filename: String,
    pub file_path: String,
    pub fingerprint: FileFingerprint,
}

impl FileFacts {
    pub fn new(path: &Path, fingerprint: FileFingerprint) -> Self {
        Self {
            raw_filename: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "unknown".to_string()),
            file_path: path.display().to_string(),
            fingerprint,
        }
    }
}

/// A record built from the filename alone, used when there is no API key, when OMDb has no
/// match (`last_lookup_unix_secs` = the lookup time), or when OMDb is unavailable (0, so the next
/// scan retries it).
pub fn unmatched_record(
    parsed: &ParsedMediaFilename,
    facts: FileFacts,
    last_lookup_unix_secs: u64,
) -> AxonCatalogRecord {
    match parsed.episode {
        Some(episode) => AxonCatalogRecord::TvSeriesEpisode {
            show_name: parsed.title.clone(),
            year_display: parsed.year.clone().unwrap_or_else(|| "Unknown".to_string()),
            series_imdb_id: String::new(),
            series_imdb_url: String::new(),
            episode_name: parsed
                .episode_title
                .clone()
                .unwrap_or_else(|| "Episode".to_string()),
            season_number: parsed.season,
            episode_number: episode,
            episode_imdb_id: String::new(),
            episode_imdb_url: String::new(),
            raw_filename: facts.raw_filename,
            file_path: facts.file_path,
            watched: false,
            fingerprint: facts.fingerprint,
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs,
            shelf_genre: String::new(),
            series_tvdb_id: String::new(),
            episode_tvdb_id: String::new(),
            omdb_pending: false,
            series_tmdb_id: String::new(),
            episode_tmdb_id: String::new(),
            series_plot: String::new(),
            series_imdb_rating: String::new(),
            imdb_rated_unix_secs: 0,
            imdb_listed_unix_secs: 0,
            added_unix_secs: 0,
        },
        None => AxonCatalogRecord::Movie {
            title: parsed.title.clone(),
            year: parsed.year.clone().unwrap_or_else(|| "Unknown".to_string()),
            imdb_id: String::new(),
            imdb_url: String::new(),
            raw_filename: facts.raw_filename,
            file_path: facts.file_path,
            watched: false,
            fingerprint: facts.fingerprint,
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs,
            shelf_genre: String::new(),
            tmdb_id: String::new(),
            omdb_pending: false,
            imdb_rated_unix_secs: 0,
            collection: String::new(),
            collection_tmdb_id: String::new(),
            collection_checked_unix_secs: 0,
            scores_checked_unix_secs: 0,
            added_unix_secs: 0,
        },
    }
}

pub(super) fn movie_record(
    movie: &OmdbTitleResponse,
    parsed: &ParsedMediaFilename,
    facts: FileFacts,
    now: u64,
) -> AxonCatalogRecord {
    let imdb_id = movie.imdb_id.clone().unwrap_or_default();
    AxonCatalogRecord::Movie {
        title: omdb_value(movie.title.as_deref())
            .unwrap_or(&parsed.title)
            .to_string(),
        year: provider_year(movie.year.as_deref())
            .and_then(|value| value.get(..4))
            .or(parsed.year.as_deref())
            .unwrap_or("Unknown")
            .to_string(),
        imdb_url: imdb_title_url(&imdb_id),
        imdb_id,
        raw_filename: facts.raw_filename,
        file_path: facts.file_path,
        watched: false,
        fingerprint: facts.fingerprint,
        details: details_from(movie),
        manual_match: false,
        last_lookup_unix_secs: now,
        shelf_genre: String::new(),
        tmdb_id: String::new(),
        omdb_pending: false,
        imdb_rated_unix_secs: 0,
        collection: String::new(),
        collection_tmdb_id: String::new(),
        collection_checked_unix_secs: 0,
        // OMDb's answer holds the scores (if it has any).
        scores_checked_unix_secs: now,
        added_unix_secs: 0,
    }
}

/// Builds a TV episode record from series data plus, when OMDb knows it, the episode itself.
/// Without episode data the episode IMDb fields stay empty (the series link is not an episode
/// link) and the details fall back to the series' own, all but the rating: the series' rating is
/// the whole show's, so an episode OMDb has no rating for has none. The poster is always the
/// series' poster: the shelf shows one cover per series.
pub(super) fn series_record(
    series: &OmdbTitleResponse,
    episode: Option<&OmdbTitleResponse>,
    parsed: &ParsedMediaFilename,
    season: Option<u32>,
    episode_number: u32,
    facts: FileFacts,
    now: u64,
) -> AxonCatalogRecord {
    let fallback_title = parsed.title.as_str();
    let series_imdb_id = series.imdb_id.clone().unwrap_or_default();
    let total_seasons = series
        .total_seasons
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let mut details = details_from(series);
    // What the series is about, before an episode's own plot takes its place in the details.
    let series_plot = details.plot.clone();
    // The series' rating is the whole show's, never an episode's: it is the series'.
    let series_imdb_rating = std::mem::take(&mut details.imdb_rating);
    details.rotten_tomatoes.clear();
    details.metacritic.clear();
    let mut episode_name = parsed
        .episode_title
        .clone()
        .unwrap_or_else(|| "Episode".to_string());
    let mut episode_imdb_id = String::new();

    if let Some(ep) = episode {
        if let Some(title) = omdb_value(ep.title.as_deref()) {
            episode_name = title.to_string();
        }
        if let Some(id) = ep.imdb_id.clone().filter(|id| !id.trim().is_empty()) {
            episode_imdb_id = id;
        }
        let ep_details = details_from(ep);
        details.rotten_tomatoes = ep_details.rotten_tomatoes;
        details.metacritic = ep_details.metacritic;
        if !ep_details.imdb_rating.is_empty() {
            details.imdb_rating = ep_details.imdb_rating;
        }
        if !ep_details.runtime.is_empty() {
            details.runtime = ep_details.runtime;
        }
        if !ep_details.genre.is_empty() {
            details.genre = ep_details.genre;
        }
        if !ep_details.director.is_empty() {
            details.director = ep_details.director;
        }
        if !ep_details.plot.is_empty() {
            details.plot = ep_details.plot;
        }
    }

    AxonCatalogRecord::TvSeriesEpisode {
        show_name: omdb_value(series.title.as_deref())
            .unwrap_or(fallback_title)
            .to_string(),
        year_display: format_tv_series_years(
            provider_year(series.year.as_deref())
                .or(parsed.year.as_deref())
                .unwrap_or("Unknown"),
            total_seasons,
        ),
        series_imdb_url: imdb_title_url(&series_imdb_id),
        series_imdb_id,
        episode_name,
        season_number: season,
        episode_number,
        episode_imdb_url: imdb_title_url(&episode_imdb_id),
        episode_imdb_id,
        raw_filename: facts.raw_filename,
        file_path: facts.file_path,
        watched: false,
        fingerprint: facts.fingerprint,
        details,
        manual_match: false,
        last_lookup_unix_secs: now,
        shelf_genre: String::new(),
        series_tvdb_id: String::new(),
        episode_tvdb_id: String::new(),
        omdb_pending: false,
        series_tmdb_id: String::new(),
        episode_tmdb_id: String::new(),
        series_plot,
        series_imdb_rating,
        imdb_rated_unix_secs: 0,
        imdb_listed_unix_secs: 0,
        added_unix_secs: 0,
    }
}

pub(super) fn candidates_from_hits(hits: Vec<OmdbSearchHit>) -> Vec<OmdbSearchCandidate> {
    // Keep the first usable row for each title. Duplicates must not use
    // up the ten places offered in Fix Match.
    let mut seen = std::collections::HashSet::new();
    hits.into_iter()
        .filter_map(|hit| {
            let imdb_id = provider_imdb_id(&hit.imdb_id)?;
            let title = omdb_value(Some(&hit.title))?;
            let media_type = hit.media_type.trim().to_ascii_lowercase();
            if !matches!(media_type.as_str(), "movie" | "series" | "episode")
                || !seen.insert(imdb_id.clone())
            {
                return None;
            }
            Some(OmdbSearchCandidate {
                imdb_id,
                title: title.to_owned(),
                year: provider_year(Some(&hit.year))
                    .unwrap_or_default()
                    .to_owned(),
                media_type,
            })
        })
        .take(10)
        .collect()
}

/// A title's runtime in minutes (`136 min`), when OMDb gives one.
pub(super) fn runtime_minutes(title: &OmdbTitleResponse) -> Option<u32> {
    title
        .runtime
        .as_deref()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}
