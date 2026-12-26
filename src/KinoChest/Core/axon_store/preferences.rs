//! The settings document: its text, and the settings read from it one by one.
use super::*;

/// The node a config document's settings are in: the document's type, namespaced to the app.
pub(super) const CONFIG_NODE: &str = "kinochest/config";

/// A word (a unit node, `dark`), as a choice between two is written.
fn word(name: &str) -> Value {
    Value::Node(Box::new(serde_axon::value::Node {
        name: name.to_string(),
        style: NodeStyle::Unit,
        attributes: Vec::new(),
        children: Vec::new(),
    }))
}

/// `settings.axn2`'s text for `config`: an AXON 2026 document (its header first) whose
/// `kinochest/config` node holds a node for each kind of setting, each with a comment saying what
/// it is: `libraries` (the one open, and a `library` node for each), `scanning` (Settings'
/// options), `view` (a word for each choice: `shelf` or `list`, `dark` or `light`), and `lookups`
/// (when an OMDb key, a TMDB token and a TVDb key were added, as date-times in UTC, or `null`).
/// It holds no keys: `keys.axn2` does. Spaced out to be read as the keys document is, and the same
/// for the same settings, so a file is rewritten only when a setting changes.
pub(super) fn config_text(config: &AppConfig) -> Result<String, String> {
    let string = |text: &str| spelled(&Value::String(text.to_string()));
    let mut out = String::from(DOCUMENT_HEADER);
    out.push_str(
        "\n\
         # KinoChest's settings: its libraries, and what was chosen in Settings and on the toolbar.\n\
         # The keys are in data/keys.axn2.\n\
         \n",
    );
    out.push_str(CONFIG_NODE);
    out.push('{');

    write_comment(
        &mut out,
        1,
        &["The libraries, and the one KinoChest opens at startup (the last one open)"],
    );
    new_line(&mut out, 1);
    out.push_str("libraries{");
    let open = match &config.active_directory {
        Some(folder) => string(folder)?,
        None => spelled(&Value::Null)?,
    };
    write_attributes(&mut out, 2, &[("open", open)]);
    for library in &config.libraries {
        out.push('\n');
        let attributes = [
            ("name", string(&library.name)?),
            ("path", string(&library.path)?),
        ];
        write_node(&mut out, 2, "library", &attributes);
    }
    new_line(&mut out, 1);
    out.push_str("}\n");

    write_comment(
        &mut out,
        1,
        &[
            "From Settings: rescan the last library at startup, and ignore samples, trailers,",
            "and other extras",
        ],
    );
    let scanning = [
        (
            "rescan_on_startup",
            spelled(&Value::Bool(config.auto_scan_on_startup))?,
        ),
        (
            "ignore_extras",
            spelled(&Value::Bool(config.ignore_samples_and_trailers))?,
        ),
    ];
    write_node(&mut out, 1, "scanning", &scanning);
    out.push('\n');

    write_comment(
        &mut out,
        1,
        &[
            "How a library is shown: on shelves or as a list (the toolbar's Shelf and List), and",
            "from Settings, dark or light (Appearance) with normal or large covers and rows (Size)",
        ],
    );
    let view = [
        (
            "layout",
            spelled(&word(if config.shelf_view { "shelf" } else { "list" }))?,
        ),
        (
            "appearance",
            spelled(&word(if config.dark_mode { "dark" } else { "light" }))?,
        ),
        (
            "covers",
            spelled(&word(if config.large_covers {
                "large"
            } else {
                "normal"
            }))?,
        ),
    ];
    write_node(&mut out, 1, "view", &view);
    out.push('\n');

    write_comment(
        &mut out,
        1,
        &[
            "When an OMDb key, a TMDB token and a TVDb key were added (in UTC): the videos",
            "left unmatched before then are looked up with them at the next scan",
        ],
    );
    let added = |secs| spelled(&stored_time(secs));
    let lookups = [
        ("omdb_key_added", added(config.omdb_key_added_unix_secs)?),
        (
            "tmdb_token_added",
            added(config.tmdb_token_added_unix_secs)?,
        ),
        ("tvdb_key_added", added(config.tvdb_key_added_unix_secs)?),
    ];
    write_node(&mut out, 1, "lookups", &lookups);
    out.push_str("\n}\n");
    // A compact input can grow past the reader's limits when expanded for
    // editing. Compare the rendered settings before replacing either file.
    let parsed = parse_config(&out)
        .map_err(|_| "Cannot save settings.axn2. The generated document could not be read.")?;
    if has_keys(&parsed) || with_all_keys(parsed, config) != *config {
        return Err("Cannot save settings.axn2. The generated document changed a setting.".into());
    }
    Ok(out)
}

/// A yes-or-no setting's value: `true` or `false`, or `null` for `default`.
fn flag(value: &Value, default: bool) -> Option<bool> {
    match value {
        Value::Bool(yes) => Some(*yes),
        Value::Null => Some(default),
        _ => None,
    }
}

/// A choice between two words: `yes` (true) or `no` (false), as a word or a string, or `null`
/// for `default`.
fn choice(value: &Value, yes: &str, no: &str, default: bool) -> Option<bool> {
    let chosen = match value {
        Value::Node(word) if word.style == NodeStyle::Unit => word.name.as_str(),
        Value::String(text) => text.as_str(),
        Value::Null => return Some(default),
        _ => return None,
    };
    match chosen {
        _ if chosen == yes => Some(true),
        _ if chosen == no => Some(false),
        _ => None,
    }
}

/// A moment, as Unix seconds: a date or date-time (see [`unix_secs_of`]), or a whole number of
/// seconds; `null` for none (0).
pub(super) fn moment(value: &Value) -> Option<u64> {
    match value {
        Value::Null => Some(0),
        Value::Int(secs) => secs.parse().ok(),
        Value::Temporal(temporal) => unix_secs_of(temporal),
        _ => None,
    }
}

/// Recovery parses isolated tokens without their document header. Keep a named zone
/// attached so the AXON parser checks it against the date and numeric offset.
pub(super) fn recovered_setting_value(raw: &str) -> Option<Value> {
    let mut options = axon_parser_options();
    options.tz_names = raw.starts_with('^');
    serde_axon::from_str_value_with(raw, options).ok()
}

/// Sets the setting `name` of the `group` node to `value` in `config`. `Ok(false)` when the group
/// has no such setting (passed over, as a setting this release does not know); an error when the
/// value is of the wrong kind, which never quotes it.
pub(super) fn set_config_setting(
    config: &mut AppConfig,
    group: &str,
    name: &str,
    value: &Value,
) -> Result<bool, String> {
    let wrong = || format!("the {group} {name} is of the wrong kind");
    match (group, name) {
        ("libraries", "open") => {
            config.active_directory = match value {
                Value::String(folder) if !folder.is_empty() => Some(folder.clone()),
                Value::String(_) | Value::Null => None,
                _ => return Err(wrong()),
            }
        }
        ("scanning", "rescan_on_startup") => {
            config.auto_scan_on_startup = flag(value, true).ok_or_else(wrong)?;
        }
        ("scanning", "ignore_extras") => {
            config.ignore_samples_and_trailers = flag(value, true).ok_or_else(wrong)?;
        }
        ("view", "layout") => {
            config.shelf_view = choice(value, "shelf", "list", true).ok_or_else(wrong)?;
        }
        ("view", "appearance") => {
            config.dark_mode = choice(value, "dark", "light", true).ok_or_else(wrong)?;
        }
        ("view", "covers") => {
            config.large_covers = choice(value, "large", "normal", false).ok_or_else(wrong)?;
        }
        ("lookups", "omdb_key_added") => {
            config.omdb_key_added_unix_secs = moment(value).ok_or_else(wrong)?;
        }
        ("lookups", "tmdb_token_added") => {
            config.tmdb_token_added_unix_secs = moment(value).ok_or_else(wrong)?;
        }
        ("lookups", "tvdb_key_added") => {
            config.tvdb_key_added_unix_secs = moment(value).ok_or_else(wrong)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// The groups of settings a config document has, as [`set_config_setting`] knows them.
const CONFIG_GROUPS: [&str; 4] = ["libraries", "scanning", "view", "lookups"];

/// Whether the `group` node of a config document has a setting called `name`.
pub(super) fn is_config_setting(group: &str, name: &str) -> bool {
    set_config_setting(&mut AppConfig::default(), group, name, &Value::Null) == Ok(true)
}

/// Library labels, paths and credentials accept only AXON text or null.
pub(super) fn text_setting(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

/// A recognised setting in the wrong layout would otherwise be treated as
/// an extension, silently lost when the document is written back.
pub(super) fn mixed_settings_layout(document: &Value) -> bool {
    let service = |name: &str| KEY_SERVICES.iter().any(|known| known.node == name);
    let group = |name: &str| CONFIG_GROUPS.contains(&name) || service(name);
    let belongs_elsewhere = |group_name: &str, field: &str| {
        CONFIG_GROUPS
            .iter()
            .any(|&other| other != group_name && is_config_setting(other, field))
            || (KeyField::find(group_name, field).is_none()
                && KEY_SERVICES
                    .iter()
                    .any(|other| KeyField::find(other.node, field).is_some()))
    };
    let misplaced = |parent: &str, field: &str| {
        field == "library" || group(field) || belongs_elsewhere(parent, field)
    };
    let misplaced_entry_field =
        |field: &str| KNOWN_SETTINGS.contains(&field) || misplaced("library", field);
    let misplaced_library = |value: &Value| {
        matches!(value, Value::Node(n) if group(&n.name) || n.name == "library"
            && (!n.children.is_empty() || n.attributes.iter().any(|(field, _)| misplaced_entry_field(field))))
    };
    match document {
        Value::Node(node) if matches!(node.name.as_str(), CONFIG_NODE | KEYS_NODE) => {
            node.attributes
                .iter()
                .any(|(name, _)| KNOWN_SETTINGS.contains(&name.as_str()) || misplaced("", name))
                || node.children.iter().any(|child| {
                    let Value::Node(part) = child else {
                        return false;
                    };
                    let name = part.name.as_str();
                    if node.name == CONFIG_NODE && service(name)
                        || node.name == KEYS_NODE && CONFIG_GROUPS.contains(&name)
                        || name == "library"
                    {
                        return true;
                    }
                    group(name)
                        && (part.attributes.iter().any(|(field, value)| {
                            KNOWN_SETTINGS.contains(&field.as_str())
                                || misplaced(name, field)
                                || name == "libraries" && field == "path"
                                || name == "libraries"
                                    && field == "open"
                                    && misplaced_library(value)
                        }) || part.children.iter().any(|child| {
                            misplaced_library(child)
                                || name != "libraries"
                                    && matches!(child, Value::Node(n) if n.name == "library")
                        }))
                })
        }
        _ => false,
    }
}

/// Reads `settings.axn2`'s text (see [`config_text`]): the settings in its `kinochest/config`
/// node, with the defaults for any not there. The header and comments may be there or not, the
/// groups and settings may come in any order, a setting with nothing after its colon (or `null`)
/// is not set, a library with no folder is passed over, and what the app does not know (another
/// group, another setting in one) is passed over.
pub(super) fn parse_config(text: &str) -> Result<AppConfig, String> {
    let document = settings_document(text).map_err(|err| parse_fault(&err))?;
    if mixed_settings_layout(&document) {
        return Err("mixed settings layouts".into());
    }
    match document {
        Value::Node(node) if node.name == CONFIG_NODE && node.style == NodeStyle::Brace => {
            settings_in(&node)
        }
        _ => Err(format!("it is not a {CONFIG_NODE} document")),
    }
}

/// The settings in a config document's `kinochest/config` node (see [`parse_config`]).
fn settings_in(node: &serde_axon::value::Node) -> Result<AppConfig, String> {
    let mut config = AppConfig::default();
    let mut names = BTreeSet::new();
    for child in &node.children {
        let group = match child {
            Value::Node(group) if group.style == NodeStyle::Brace => group,
            // A stray word or value, which only a group's node may hold.
            _ => {
                return Err(format!(
                    "something in {CONFIG_NODE} that is not a group of settings"
                ));
            }
        };
        if CONFIG_GROUPS.contains(&group.name.as_str()) && !names.insert(&group.name) {
            return Err("duplicate settings group".into());
        }
        // With an empty "open:" followed by a library, AXON reads the first
        // library as the attribute's value. Recover that child from the parsed
        // tree so no text inside a quoted or raw string is reinterpreted.
        let mut first_library = None;
        for (name, value) in &group.attributes {
            if group.name == "libraries"
                && name == "open"
                && matches!(value, Value::Node(n) if n.name == "library" && n.style == NodeStyle::Brace)
            {
                first_library = Some(value);
                continue;
            }
            set_config_setting(&mut config, &group.name, name, value)?;
        }
        if group.name == "libraries" {
            for item in first_library.into_iter().chain(&group.children) {
                let library = match item {
                    Value::Node(library) if library.style == NodeStyle::Brace => library,
                    _ => return Err("something in libraries that is not a library".to_string()),
                };
                if library.name != "library" {
                    continue;
                }
                if !library.children.is_empty() {
                    return Err("something in a library that is not its name or folder".into());
                }
                let mut entry = LibraryEntry {
                    name: String::new(),
                    path: String::new(),
                };
                for (name, value) in &library.attributes {
                    let field = match name.as_str() {
                        "name" => &mut entry.name,
                        "path" => &mut entry.path,
                        _ => continue,
                    };
                    *field = text_setting(value)
                        .ok_or_else(|| format!("the library {name} is of the wrong kind"))?;
                }
                if !entry.path.is_empty() {
                    config.libraries.push(entry);
                }
            }
        } else if CONFIG_GROUPS.contains(&group.name.as_str()) && !group.children.is_empty() {
            return Err(format!("something in {} that is not a setting", group.name));
        }
    }
    normalize_libraries(&mut config);
    Ok(config)
}

/// Keep one sidebar entry per catalogue, using its original spelling for the selection.
pub(super) fn normalize_libraries(config: &mut AppConfig) {
    let mut seen = BTreeSet::new();
    let open = config.active_directory.as_deref().map(library_key);
    config.libraries.retain(|entry| {
        let key = library_key(&entry.path);
        if seen.contains(&key) {
            return false;
        }
        if open.as_ref() == Some(&key) {
            config.active_directory = Some(entry.path.clone());
        }
        seen.insert(key)
    });
}

/// A preferences-only document omits the group. An explicit empty group clears it.
pub(super) fn has_library_group(text: &str) -> bool {
    matches!(settings_document(text), Ok(Value::Node(node))
        if node.children.iter().any(|child| matches!(child, Value::Node(group) if group.name == "libraries")))
}

/// Known field names that would silently disappear if placed in a different group.
const KNOWN_SETTINGS: [&str; 13] = [
    "omdb_api_key",
    "omdb_key_added_unix_secs",
    "active_directory",
    "auto_scan_on_startup",
    "ignore_samples_and_trailers",
    "shelf_view",
    "dark_mode",
    "large_covers",
    "tvdb_api_key",
    "tvdb_pin",
    "tvdb_key_added_unix_secs",
    "tmdb_read_access_token",
    "tmdb_token_added_unix_secs",
];
