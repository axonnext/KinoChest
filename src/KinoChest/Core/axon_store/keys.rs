//! The services' keys, kept in a document of their own.
use super::*;

/// The node a keys document's keys are in: the document's type, namespaced to the app.
pub(super) const KEYS_NODE: &str = "kinochest/keys";

/// One of the keys, as a keys document has it: in its service's node, under its name there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyField {
    OmdbApiKey,
    TmdbReadAccessToken,
    TvdbApiKey,
    TvdbPin,
}

impl KeyField {
    /// The key's name in its service's node.
    fn name(self) -> &'static str {
        match self {
            KeyField::OmdbApiKey | KeyField::TvdbApiKey => "api_key",
            KeyField::TmdbReadAccessToken => "read_access_token",
            KeyField::TvdbPin => "pin",
        }
    }

    fn of(self, config: &AppConfig) -> &str {
        match self {
            KeyField::OmdbApiKey => &config.omdb_api_key,
            KeyField::TmdbReadAccessToken => &config.tmdb_read_access_token,
            KeyField::TvdbApiKey => &config.tvdb_api_key,
            KeyField::TvdbPin => &config.tvdb_pin,
        }
    }

    pub(super) fn set(self, config: &mut AppConfig, value: String) {
        match self {
            KeyField::OmdbApiKey => config.omdb_api_key = value,
            KeyField::TmdbReadAccessToken => config.tmdb_read_access_token = value,
            KeyField::TvdbApiKey => config.tvdb_api_key = value,
            KeyField::TvdbPin => config.tvdb_pin = value,
        }
    }

    /// The key called `name` in the node of `service`, if there is one.
    pub(super) fn find(service: &str, name: &str) -> Option<KeyField> {
        KEY_SERVICES
            .iter()
            .filter(|known| known.node == service)
            .flat_map(|known| known.keys)
            .copied()
            .find(|key| key.name() == name)
    }
}

/// A service's part of a keys document: its node, the comment above it, and its keys.
pub(super) struct KeyService {
    pub(super) node: &'static str,
    about: &'static [&'static str],
    keys: &'static [KeyField],
}

/// The services in a keys document, in its order (their nodes' names'), each said in the words
/// Settings uses for its key.
pub(super) const KEY_SERVICES: [KeyService; 3] = [
    KeyService {
        node: "omdb",
        about: &["OMDb API Key, for movies and IMDb ratings (a free key from omdbapi.com)"],
        keys: &[KeyField::OmdbApiKey],
    },
    KeyService {
        node: "tmdb",
        about: &[
            "TMDB API Read Access Token, for movies, TV shows and posters",
            "(the long token on themoviedb.org, not the API Key)",
        ],
        keys: &[KeyField::TmdbReadAccessToken],
    },
    KeyService {
        node: "tvdb",
        about: &[
            "TVDb API Key and PIN, for TV shows",
            "(the PIN only for a subscriber-supported key)",
        ],
        keys: &[KeyField::TvdbApiKey, KeyField::TvdbPin],
    },
];

/// `keys.axn2`'s text for `config`'s keys: an AXON 2026 document (its `axon{edition:"2026"}`
/// header first) whose `kinochest/keys` node holds a node for each service, with a comment saying
/// what its keys are, and its keys, each written even when empty so it has a line to fill in.
/// Spaced out to be read: a blank line after the header, after the comment on the file, and
/// between the services, a space after each key's colon, and a service's values lined up. It is
/// the same for the same keys, so a file is rewritten only when a key changes.
pub(super) fn keys_text(config: &AppConfig) -> Result<String, String> {
    let mut out = String::from(DOCUMENT_HEADER);
    out.push_str(
        "\n\
         # The keys KinoChest looks titles and posters up with.\n\
         # They are kept here in plain text, so keep this file private.\n\
         \n",
    );
    out.push_str(KEYS_NODE);
    out.push('{');
    for (i, service) in KEY_SERVICES.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        write_comment(&mut out, 1, service.about);
        let mut keys = Vec::with_capacity(service.keys.len());
        for key in service.keys {
            keys.push((
                key.name(),
                spelled(&Value::String(key.of(config).to_string()))?,
            ));
        }
        write_node(&mut out, 1, service.node, &keys);
    }
    out.push_str("\n}\n");
    let parsed = parse_keys(&out)
        .map_err(|_| "Cannot save keys.axn2. The generated document could not be read.")?;
    if !same_keys(&parsed, config) {
        return Err("Cannot save keys.axn2. The generated document changed a credential.".into());
    }
    Ok(out)
}

fn same_keys(first: &AppConfig, second: &AppConfig) -> bool {
    KEY_SERVICES
        .iter()
        .flat_map(|service| service.keys)
        .all(|field| field.of(first) == field.of(second))
}

/// Reads a keys file's text (see [`keys_text`]): the keys in its `kinochest/keys` node, with the
/// defaults for every other setting. The header and comments may be there or not, a key with
/// nothing after its colon (or `null`) is not set, and what the app does not know (another
/// service's node, another name in a service's) is passed over. Errors never quote the file.
pub(super) fn parse_keys(text: &str) -> Result<AppConfig, String> {
    let document = settings_document(text).map_err(|err| parse_fault(&err))?;
    if mixed_settings_layout(&document) {
        return Err("mixed settings layouts".into());
    }
    match document {
        Value::Node(node) if node.name == KEYS_NODE && node.style == NodeStyle::Brace => {
            keys_in(&node)
        }
        _ => Err(format!("it is not a {KEYS_NODE} document")),
    }
}

/// The keys in a keys document's `kinochest/keys` node (see [`parse_keys`]).
fn keys_in(node: &serde_axon::value::Node) -> Result<AppConfig, String> {
    let mut config = AppConfig::default();
    let mut names = BTreeSet::new();
    for child in &node.children {
        let service = match child {
            Value::Node(service) if service.style == NodeStyle::Brace => service,
            // A stray word or value, which only a service's node may hold.
            _ => return Err(format!("something in {KEYS_NODE} that is not a service")),
        };
        let known = KEY_SERVICES.iter().any(|known| known.node == service.name);
        if known && !names.insert(&service.name) {
            return Err("duplicate settings group".into());
        }
        if known && !service.children.is_empty() {
            return Err(format!("something in {} that is not a key", service.name));
        }
        for (name, value) in &service.attributes {
            let Some(key) = KeyField::find(&service.name, name) else {
                continue;
            };
            let text = text_setting(value)
                .ok_or_else(|| format!("the {} {name} is not text", service.name))?;
            key.set(&mut config, text);
        }
    }
    Ok(config)
}

/// Whether `config` holds any key.
pub(super) fn has_keys(config: &AppConfig) -> bool {
    !config.omdb_api_key.is_empty()
        || !config.tvdb_api_key.is_empty()
        || !config.tvdb_pin.is_empty()
        || !config.tmdb_read_access_token.is_empty()
}

/// `config` with the four keys `keys` holds, empty ones included.
pub(super) fn with_all_keys(mut config: AppConfig, keys: &AppConfig) -> AppConfig {
    config.omdb_api_key.clone_from(&keys.omdb_api_key);
    config.tvdb_api_key.clone_from(&keys.tvdb_api_key);
    config.tvdb_pin.clone_from(&keys.tvdb_pin);
    config
        .tmdb_read_access_token
        .clone_from(&keys.tmdb_read_access_token);
    config
}

/// Credentials read from a KinoChest keys document. Missing fields remain empty.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ImportedKeys {
    pub omdb_api_key: String,
    pub tvdb_api_key: String,
    /// Taken with the TVDb key it belongs to, even when empty.
    pub tvdb_pin: String,
    pub tmdb_read_access_token: String,
}

impl fmt::Debug for ImportedKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the keys themselves: only which ones there are.
        write!(f, "ImportedKeys({})", self.names().join(", "))
    }
}

impl ImportedKeys {
    /// The services the keys are for, in the order Settings lists them.
    pub fn names(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if !self.omdb_api_key.is_empty() {
            names.push("OMDb");
        }
        if !self.tvdb_api_key.is_empty() {
            names.push("TVDb");
        }
        if !self.tmdb_read_access_token.is_empty() {
            names.push("TMDB");
        }
        names
    }
}

/// A settings file is a few hundred bytes; anything over this is another kind of file.
const LARGEST_SETTINGS_FILE: u64 = 1024 * 1024;

/// Import credentials from a keys document without changing the source.
/// Recover readable service fields from damaged documents. Errors never quote credentials.
pub fn read_keys_from(path: &Path) -> Result<ImportedKeys, String> {
    let mut bytes = Vec::new();
    open_settings_file(path)
        .and_then(|file| file.take(LARGEST_SETTINGS_FILE + 1).read_to_end(&mut bytes))
        .map_err(|err| err.to_string())?;
    if bytes.len() as u64 > LARGEST_SETTINGS_FILE {
        return Err("it is too large to be a KinoChest keys file".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string())?;
    let config = match parse_keys(&text) {
        Ok(config) => config,
        Err(reason) if protected_settings(SettingsFile::Keys, &text, &reason) => {
            return Err("it is not a KinoChest keys file".into());
        }
        Err(_) => match salvage_keys(&text) {
            Some(salvage) => salvage.config,
            None => return Err("it is not a KinoChest keys file".to_string()),
        },
    };
    let tvdb_api_key = config.tvdb_api_key.trim().to_string();
    let keys = ImportedKeys {
        omdb_api_key: config.omdb_api_key.trim().to_string(),
        tvdb_pin: if tvdb_api_key.is_empty() {
            String::new()
        } else {
            config.tvdb_pin.trim().to_string()
        },
        tvdb_api_key,
        tmdb_read_access_token: config.tmdb_read_access_token.trim().to_string(),
    };
    if keys.names().is_empty() {
        return Err("it holds no keys".to_string());
    }
    Ok(keys)
}
