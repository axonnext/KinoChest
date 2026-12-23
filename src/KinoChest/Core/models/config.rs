//! The settings in use.
/// In-memory preferences and credentials. Separate AXON documents keep
/// credentials in keys.axn2 and preferences in settings.axn2.
#[derive(Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub omdb_api_key: String,
    /// Last OMDb key change. A scan retries unmatched videos looked up before then.
    pub omdb_key_added_unix_secs: u64,
    pub active_directory: Option<String>,
    pub libraries: Vec<LibraryEntry>,
    pub auto_scan_on_startup: bool,
    pub ignore_samples_and_trailers: bool,
    /// Show the library as shelves of covers (else as a list). Remembered between sessions.
    pub shelf_view: bool,
    /// Dark colours (else light), as chosen in Settings.
    pub dark_mode: bool,
    /// Large covers, 120 × 180 rather than 80 × 120, for big monitors, as chosen in Settings.
    pub large_covers: bool,
    /// TVDb project API key and subscriber PIN.
    pub tvdb_api_key: String,
    pub tvdb_pin: String,
    /// Last TVDb key or PIN change. A scan retries unmatched episodes looked up before then.
    pub tvdb_key_added_unix_secs: u64,
    /// TMDB API Read Access Token.
    pub tmdb_read_access_token: String,
    /// Last TMDB token change. A scan retries unmatched videos looked up before then.
    pub tmdb_token_added_unix_secs: u64,
}

// Configuration may be nested in a load result or error diagnostic. Only
// explicitly listed, non-sensitive fields belong in diagnostic output.
impl std::fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConfig")
            .field("library_count", &self.libraries.len())
            .field("auto_scan_on_startup", &self.auto_scan_on_startup)
            .field(
                "ignore_samples_and_trailers",
                &self.ignore_samples_and_trailers,
            )
            .field("shelf_view", &self.shelf_view)
            .field("dark_mode", &self.dark_mode)
            .field("large_covers", &self.large_covers)
            .finish_non_exhaustive()
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            omdb_api_key: String::new(),
            omdb_key_added_unix_secs: 0,
            active_directory: None,
            libraries: Vec::new(),
            auto_scan_on_startup: true,
            ignore_samples_and_trailers: true,
            shelf_view: true,
            dark_mode: true,
            large_covers: false,
            tvdb_api_key: String::new(),
            tvdb_pin: String::new(),
            tvdb_key_added_unix_secs: 0,
            tmdb_read_access_token: String::new(),
            tmdb_token_added_unix_secs: 0,
        }
    }
}

/// A saved video directory shown in the left sidebar library switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub name: String,
    pub path: String,
}
