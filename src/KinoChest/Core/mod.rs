//! Libraries, scanning, lookups, storage and OS services. Nothing here uses Slint or asks the user
//! anything. The caller shows the results and supplies any decision.
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) mod air_date;
pub(crate) mod axon_store;
pub(crate) mod background;
pub(crate) mod catalogue;
pub(crate) mod collections;
pub(crate) mod deletion;
pub(crate) mod disk_worker;
pub(crate) mod exchange;
#[cfg(test)]
pub(crate) mod fixtures;
pub(crate) mod folder_watch;
pub(crate) mod help;
pub(crate) mod imdb_data;
pub(crate) mod lookup;
pub(crate) mod media_identity;
pub(crate) mod merge;
pub(crate) mod metadata;
pub(crate) mod models;
pub(crate) mod omdb;
pub(crate) mod parallel;
pub(crate) mod parser;
pub(crate) mod playback;
pub(crate) mod posters;
pub(crate) mod regions;
pub(crate) mod release_name;
pub(crate) mod rematch;
pub(crate) mod replies;
pub(crate) mod resources;
pub(crate) mod scanner;
pub(crate) mod scores;
pub(crate) mod shelf;
pub(crate) mod shell;
pub(crate) mod signature;
pub(crate) mod technical;
#[cfg(test)]
pub(crate) mod test_server;
pub(crate) mod tmdb;
pub(crate) mod tvdb;
pub(crate) mod unsorted_providers;
pub(crate) mod update;
pub(crate) mod video_files;
pub(crate) mod visibility;

pub(crate) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
