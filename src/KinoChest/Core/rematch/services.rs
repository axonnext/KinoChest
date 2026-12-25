//! The services Fix Match searches and applies, and what it says about them. Pasted text is never
//! quoted back: an address can carry private query data.
use crate::Core::{
    lookup::Lookup,
    models::{self, AppConfig},
    omdb::{self, FileFacts, OmdbClient},
    parser, rematch,
    tmdb::{self, TmdbClient, TmdbKind, TmdbToken},
    tvdb::{self, TvdbCredentials},
    unix_now,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Fix Match candidates, as (ID, label), and the service that found them.
pub(crate) struct FoundCandidates {
    /// (ID to apply, label), from `service`.
    pub(crate) items: Vec<(String, String)>,
    /// The service whose matches these are (the last one asked when none had any).
    service: &'static str,
    /// What went wrong with the services whose searches failed.
    failed: Vec<String>,
    /// The services that answered with no match.
    empty: Vec<&'static str>,
}

/// What Fix Match was asked to apply.
pub(crate) enum Chosen {
    Tmdb(tmdb::TmdbRef),
    Tvdb(tvdb::TvdbShowRef),
    Imdb(String),
}

/// Only the address before its query or fragment identifies the service.
/// The individual parsers receive the full address for IDs in query parameters.
fn provider_hint(chosen: &str) -> String {
    chosen
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Only a title identifier belongs in the status line or a worker request.
/// Discard pasted query parameters and never quote rejected input.
fn pasted_imdb_id(input: &str) -> Result<String, &'static str> {
    omdb::normalize_imdb_id(input)
        .ok_or("Enter an IMDb title ID (tt followed by 7–10 digits) or an IMDb title address.")
}

/// Reject an incomplete entry in the open dialogue, before consuming
/// the file selection or launching a worker. Never echo pasted query data.
pub(crate) fn match_choice(
    input: &str,
    whole_show: bool,
    omdb: bool,
    tvdb: bool,
    tmdb: bool,
) -> Result<Chosen, String> {
    let hint = provider_hint(input);
    if let Some(title) = tmdb::parse_tmdb_ref(input) {
        let title = if whole_show {
            rematch::tmdb_show(title)?
        } else {
            title
        };
        if !tmdb {
            return Err("Enter a TMDB API Read Access Token in Settings first.".into());
        }
        return Ok(Chosen::Tmdb(title));
    }
    if hint.starts_with("tmdb") || hint.contains("themoviedb.org") || hint.contains("tmdb.org") {
        return Err("Paste a TMDB movie or TV page address, or an ID such as tmdb:tv/1396.".into());
    }
    if let Some(show) = tvdb::parse_tvdb_show(input) {
        if !tvdb {
            return Err("Enter a TVDb API key in Settings first.".into());
        }
        return Ok(Chosen::Tvdb(show));
    }
    if hint.starts_with("tvdb") || hint.contains("thetvdb.com") {
        return Err("Paste a TVDb series page address or an ID such as tvdb:81189.".into());
    }
    let id = pasted_imdb_id(input)?;
    if !omdb && !tmdb {
        return Err("Enter a TMDB token or an OMDb API key in Settings first.".into());
    }
    Ok(Chosen::Imdb(id))
}

/// The services a Fix Match asks. One set serves every episode of a show, so what they have
/// given (a show, its episodes) is fetched once.
pub(crate) struct FixMatchServices {
    lookup: Lookup,
    pub(crate) omdb: OmdbClient,
    has_tmdb: bool,
    has_omdb: bool,
}

impl FixMatchServices {
    pub(crate) fn new(
        api_key: String,
        tvdb: TvdbCredentials,
        tmdb: TmdbToken,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            has_tmdb: tmdb.is_set(),
            has_omdb: !api_key.trim().is_empty(),
            omdb: OmdbClient::new(api_key.clone(), Some(cancel.clone())),
            lookup: Lookup::new(api_key, tvdb, tmdb, Some(cancel)),
        }
    }

    /// The services of a test, by the keys they were given.
    #[cfg(test)]
    pub(crate) fn with_clients(
        omdb: impl Fn() -> OmdbClient,
        tvdb: tvdb::TvdbClient,
        tmdb: TmdbClient,
    ) -> Self {
        Self {
            has_tmdb: tmdb.has_token(),
            has_omdb: omdb().has_api_key(),
            omdb: omdb(),
            lookup: Lookup::with_clients(omdb(), tvdb, tmdb),
        }
    }

    pub(crate) fn series_choice(&mut self, choice: Chosen) -> Result<Chosen, String> {
        let Chosen::Imdb(raw) = choice else {
            return Ok(choice);
        };
        let id = omdb::normalize_imdb_id(&raw).ok_or("Enter a valid series IMDb ID.")?;
        if self.has_tmdb
            && let Some(show) = self.lookup.imdb_show(&id)?
        {
            return Ok(Chosen::Tmdb(show));
        }
        if !self.has_omdb {
            return Err("This series ID could not be verified.".into());
        }
        self.omdb.require_series_id(&id)?;
        self.has_tmdb = false;
        Ok(Chosen::Imdb(id))
    }

    /// Resolve the chosen title with the reviewed episode position on the worker.
    pub(crate) fn apply(
        &mut self,
        pick: &Chosen,
        path: &Path,
        parsed: &parser::ParsedMediaFilename,
        fingerprint: models::FileFingerprint,
    ) -> Result<models::AxonCatalogRecord, String> {
        let facts = FileFacts::new(path, fingerprint);
        let now = unix_now();
        match pick {
            Chosen::Tmdb(title) => self.lookup.apply_tmdb(title, parsed, facts, now),
            Chosen::Tvdb(show) => self.lookup.apply_tvdb_show(show, parsed, facts, now),
            Chosen::Imdb(id) => self.apply_imdb_id(id, parsed, facts, now),
        }
    }

    /// Fix Match with an IMDb ID: identified on TMDB when there is a token (IMDb's data then
    /// comes from OMDb, as in a scan), else on OMDb, which is also asked when TMDB does not know
    /// the ID or cannot be reached.
    fn apply_imdb_id(
        &mut self,
        id: &str,
        parsed: &parser::ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<models::AxonCatalogRecord, String> {
        let imdb_id = pasted_imdb_id(id)?;
        if self.has_tmdb {
            match self
                .lookup
                .apply_imdb_via_tmdb(&imdb_id, parsed, facts.clone(), now)
            {
                Ok(Some(record)) => return Ok(record),
                Ok(None) if !self.has_omdb => {
                    return Err(format!("TMDB has no title with IMDb ID {imdb_id}."));
                }
                Err(err) if !self.has_omdb => return Err(err),
                // OMDb is asked instead.
                Ok(None) | Err(_) => {}
            }
        }
        self.omdb.fetch_by_imdb_id(&imdb_id, parsed, facts, now)
    }
}

/// A service Fix Match can search.
pub(crate) enum SearchService {
    Tvdb(TvdbCredentials),
    Tmdb(TmdbToken, TmdbKind),
    Omdb(String),
}

impl SearchService {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            SearchService::Tvdb(_) => "TVDb",
            SearchService::Tmdb(..) => "TMDB",
            SearchService::Omdb(_) => "OMDb",
        }
    }

    /// The titles matching `query`, as (ID to apply, label).
    fn search(
        self,
        query: &str,
        year: Option<&str>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Vec<(String, String)>, String> {
        let labelled = |name: &str, year: &str, kind: &str| {
            if year.is_empty() {
                format!("{name} [{kind}]")
            } else {
                format!("{name} ({year}) [{kind}]")
            }
        };
        match self {
            SearchService::Tvdb(credentials) => tvdb::TvdbClient::new(credentials, Some(cancel))
                .search_candidates(query, year)
                .map(|shows| {
                    shows
                        .into_iter()
                        .map(|show| {
                            let label = labelled(&show.name, &show.year, "TVDb show");
                            (format!("tvdb:{}", show.id), label)
                        })
                        .collect()
                })
                .map_err(|err| err.to_string()),
            SearchService::Tmdb(token, kind) => {
                let client = TmdbClient::new(token, Some(cancel));
                let found = match kind {
                    TmdbKind::Movie => client.search_movie_candidates(query, year),
                    TmdbKind::Show => client.search_show_candidates(query, year),
                };
                found
                    .map(|titles| {
                        titles
                            .into_iter()
                            .map(|title| {
                                let kind = match title.kind {
                                    TmdbKind::Movie => "TMDB movie",
                                    TmdbKind::Show => "TMDB show",
                                };
                                (title.reference(), labelled(&title.title, &title.year, kind))
                            })
                            .collect()
                    })
                    .map_err(|err| err.to_string())
            }
            SearchService::Omdb(key) => OmdbClient::new(key, Some(cancel))
                .search_candidates(query, year)
                .map(|hits| {
                    hits.into_iter()
                        .map(|hit| {
                            let label =
                                format!("{} ({}) [{}]", hit.title, hit.year, hit.media_type);
                            (hit.imdb_id, label)
                        })
                        .collect()
                })
                .map_err(|err| err.to_string()),
        }
    }
}

/// The services Fix Match searches for a title, in the order they are asked: TVDb, TMDB, then
/// OMDb for an episode; TMDB, then OMDb for a movie. Only those with a key.
pub(crate) fn search_services(config: &AppConfig, is_episode: bool) -> Vec<SearchService> {
    let mut services = Vec::new();
    let tvdb = TvdbCredentials::new(&config.tvdb_api_key, &config.tvdb_pin);
    if is_episode && tvdb.is_set() {
        services.push(SearchService::Tvdb(tvdb));
    }
    let tmdb = TmdbToken::new(&config.tmdb_read_access_token);
    if tmdb.is_set() {
        let kind = if is_episode {
            TmdbKind::Show
        } else {
            TmdbKind::Movie
        };
        services.push(SearchService::Tmdb(tmdb, kind));
    }
    if !config.omdb_api_key.trim().is_empty() {
        services.push(SearchService::Omdb(config.omdb_api_key.clone()));
    }
    services
}

/// Searches each service in turn until one has matches. An error only when every search failed.
pub(crate) fn search_in_order(
    services: Vec<SearchService>,
    query: &str,
    year: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> Result<FoundCandidates, String> {
    let mut found = FoundCandidates {
        items: Vec::new(),
        service: "",
        failed: Vec::new(),
        empty: Vec::new(),
    };
    for service in services {
        let name = service.name();
        found.service = name;
        if cancel.load(Ordering::Relaxed) {
            return Err("Search cancelled.".into());
        }
        match service.search(query, year, cancel.clone()) {
            Ok(items) if !items.is_empty() => {
                found.items = items;
                return Ok(found);
            }
            Ok(_) => found.empty.push(name),
            Err(err) => found.failed.push(err),
        }
    }
    if found.empty.is_empty() {
        Err(found.failed.join("; "))
    } else {
        Ok(found)
    }
}

/// `A`, `A and B`, `A, B, and C` (or with `or`).
pub(crate) fn listed(names: &[&str], joiner: &str) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [first, second] => format!("{first} {joiner} {second}"),
        [rest @ .., last] => format!("{}, {joiner} {last}", rest.join(", ")),
    }
}

/// What Fix Match says about a search: the problems met, which services had no match, and how
/// many matches the one that answered found.
pub(crate) fn rematch_status(found: &FoundCandidates) -> String {
    let mut text: String = found
        .failed
        .iter()
        .map(|problem| {
            let problem = problem.trim_end_matches('.');
            format!("{problem}. ")
        })
        .collect();
    let count = found.items.len();
    if count == 0 {
        text.push_str(&match found.empty.as_slice() {
            [one] => format!("No {one} matches."),
            [first, second] => format!("Neither {first} nor {second} has a match."),
            names => format!("None of {} has a match.", listed(names, "or")),
        });
        text.push_str(" Try a shorter title, or paste an ID or URL in the box under the search.");
        return text;
    }
    if found.failed.is_empty() && found.empty.is_empty() {
        text.push_str(&format!("Found {count} match(es)."));
    } else if found.empty.is_empty() {
        text.push_str(&format!("{} found {count}.", found.service));
    } else {
        let verb = if found.empty.len() == 1 {
            "has"
        } else {
            "have"
        };
        text.push_str(&format!(
            "{} {verb} no match; {} found {count}.",
            listed(&found.empty, "and"),
            found.service
        ));
    }
    text.push_str(" Select one to apply it.");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_match_displays_only_the_title_id_from_pasted_text() {
        let address = "https://www.imdb.com/title/tt0133093/?ref_=private-text";
        assert_eq!(pasted_imdb_id(address).as_deref(), Ok("tt0133093"));
        for suffix in ["?ref_=themoviedb.org", "#thetvdb.com"] {
            let pasted = format!("https://www.imdb.com/title/tt0133093/{suffix}");
            assert_eq!(
                provider_hint(&pasted),
                "https://www.imdb.com/title/tt0133093/"
            );
            assert_eq!(pasted_imdb_id(&pasted).as_deref(), Ok("tt0133093"));
        }
        assert!(
            !pasted_imdb_id("private-text")
                .unwrap_err()
                .contains("private-text")
        );
        assert!(pasted_imdb_id("  ").is_err());
    }

    #[test]
    fn fix_match_validation_explains_unusable_choices_without_echoing_private_data() {
        for (input, provider) in [
            ("tt12345", "IMDb"),
            ("https://themoviedb.org/person/bad?private=secret", "TMDB"),
            ("tvdb:oops", "TVDb"),
            ("https://thetvdb.com/?private=secret", "TVDb"),
        ] {
            let message = match_choice(input, false, true, true, true).err().unwrap();
            assert!(
                message.contains(provider) && !message.contains("secret"),
                "{message}"
            );
        }
        for input in ["tt1234567", "tvdb:81189", "tmdb:tv/1396"] {
            assert!(
                match_choice(input, false, false, false, false)
                    .err()
                    .unwrap()
                    .contains("Settings")
            );
        }
        assert!(match_choice("tmdb:movie/603", true, true, true, true).is_err());
        assert!(matches!(
            match_choice("tmdb:movie/603", false, false, false, true),
            Ok(Chosen::Tmdb(_))
        ));
        assert!(matches!(
            match_choice("tvdb:81189", true, false, true, false),
            Ok(Chosen::Tvdb(_))
        ));
        assert!(matches!(
            match_choice("tt1234567", false, true, false, false),
            Ok(Chosen::Imdb(_))
        ));
    }
}
