//! What can still be read from a damaged settings or keys document.
use super::*;

/// Recover readable settings and library folders from a damaged config document.
/// Leave unreadable settings at their defaults and report the affected lines.
pub(super) fn salvage_config(text: &str) -> Option<Salvage> {
    /// What a name in the file is, where it is.
    enum Place<'a> {
        /// A setting of this group.
        Setting(&'a str),
        /// A library's name or path.
        Library,
        /// Anything else: passed over.
        Other,
    }
    let tokens = settings_pieces(without_bom(text));
    let pieces = settings_body(&tokens);
    let mut config = AppConfig::default();
    let mut unreadable = BTreeSet::new();
    let mut read_any = false;
    // The node each open bracket belongs to, innermost last (`None` for a map or a list).
    let mut open: Vec<Option<&str>> = Vec::new();
    // The library being read, while inside its node.
    let mut library: Option<PartialLibrary> = None;
    let mut i = 0;
    while i < pieces.len() {
        let (line, piece) = pieces[i];
        i += 1;
        match piece {
            // A node's name, its body following.
            Piece::Value(name) if node_follows(pieces, i) => {
                i += 1;
                if name == "library"
                    && matches!(open.as_slice(), [Some(CONFIG_NODE), Some("libraries")])
                {
                    library = Some(PartialLibrary::default());
                }
                open.push(Some(name));
            }
            Piece::Open(_) => open.push(None),
            Piece::Close => {
                let closes_library = matches!(
                    open.as_slice(),
                    [Some(CONFIG_NODE), Some("libraries"), Some("library")]
                );
                if closes_library && let Some(done) = library.take() {
                    read_any |= done.finish(&mut config);
                }
                open.pop();
            }
            Piece::Name(name) => {
                let name = name.trim_matches('"');
                let place = match open.as_slice() {
                    [Some(CONFIG_NODE), Some(group)] if is_config_setting(group, name) => {
                        Place::Setting(group)
                    }
                    [Some(CONFIG_NODE), Some("libraries"), Some("library")]
                        if matches!(name, "name" | "path") =>
                    {
                        Place::Library
                    }
                    _ => Place::Other,
                };
                let Some(raw) = value_piece(pieces, i) else {
                    // Nothing after the colon: not set, as when the file parses. A value in
                    // brackets, which no setting takes, cannot be read; a string left open is
                    // reported as a piece of its own.
                    let bracketed = matches!(pieces.get(i), Some((_, Piece::Open(_))));
                    if bracketed && !matches!(place, Place::Other) {
                        unreadable.insert(line);
                        if let (Place::Library, Some(entry)) = (&place, &mut library)
                            && name == "path"
                        {
                            entry.broken = true;
                        }
                    }
                    continue;
                };
                i += 1;
                let value = recovered_setting_value(raw);
                match place {
                    Place::Setting(group) => {
                        let set =
                            value.map(|value| set_config_setting(&mut config, group, name, &value));
                        match set {
                            Some(Ok(_)) => read_any = true,
                            _ => {
                                unreadable.insert(line);
                            }
                        }
                    }
                    Place::Library => {
                        let Some(entry) = &mut library else { continue };
                        match value.as_ref().and_then(text_setting) {
                            Some(text) if name == "name" => entry.name = Some(text),
                            Some(text) => entry.path = Some(text),
                            None => {
                                // An unreadable label does not invalidate a
                                // separate, unambiguous folder path.
                                entry.broken |= name == "path";
                                unreadable.insert(line);
                            }
                        }
                    }
                    Place::Other => {}
                }
            }
            // A value with no name, or a string left open.
            Piece::Value(_) | Piece::Broken => {
                unreadable.insert(line);
                if let Some(entry) = &mut library
                    && matches!(
                        open.as_slice(),
                        [Some(CONFIG_NODE), Some("libraries"), Some("library")]
                    )
                {
                    entry.broken = true;
                }
            }
        }
    }
    // A library left open at the end of the file.
    if let Some(done) = library {
        read_any |= done.finish(&mut config);
    }
    if !read_any {
        return None;
    }
    normalize_libraries(&mut config);
    Some(Salvage {
        config,
        unreadable_lines: unreadable.into_iter().collect(),
    })
}

/// Whether the piece at `pieces[i]` opens a brace body: the piece before it is then a node's
/// name, not a value.
fn node_follows(pieces: &[(usize, Piece<'_>)], i: usize) -> bool {
    matches!(pieces.get(i), Some((_, Piece::Open('{'))))
}

/// The value after a name whose colon ends at `pieces[i]`: the next piece when it is a value and
/// not a node's name (a name with nothing after its colon, before a node on a later line).
fn value_piece<'a>(pieces: &[(usize, Piece<'a>)], i: usize) -> Option<&'a str> {
    match pieces.get(i) {
        Some(&(_, Piece::Value(raw))) if !node_follows(pieces, i + 1) => Some(raw),
        _ => None,
    }
}

/// Recover readable keys from their service nodes in a damaged keys document.
/// Leave unreadable keys empty and report the affected lines.
pub(super) fn salvage_keys(text: &str) -> Option<Salvage> {
    let pieces = settings_pieces(without_bom(text));
    let mut config = AppConfig::default();
    let mut unreadable = BTreeSet::new();
    let mut read_any = false;
    // The node each open bracket belongs to, innermost last (`None` for a map or a list).
    let mut open: Vec<Option<&str>> = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let (line, piece) = pieces[i];
        i += 1;
        match piece {
            // A node's name, its body following.
            Piece::Value(name) if node_follows(&pieces, i) => {
                i += 1;
                open.push(Some(name));
            }
            Piece::Open(_) => open.push(None),
            Piece::Close => {
                open.pop();
            }
            Piece::Name(name) => {
                let key = match open.as_slice() {
                    [Some(KEYS_NODE), Some(service)] => {
                        KeyField::find(service, name.trim_matches('"'))
                    }
                    _ => None,
                };
                let Some(raw) = value_piece(&pieces, i) else {
                    // Nothing after the colon: not set, as when the file parses. A key's value
                    // in brackets cannot be read; a string left open is reported as a piece of
                    // its own.
                    if key.is_some() && matches!(pieces.get(i), Some((_, Piece::Open(_)))) {
                        unreadable.insert(line);
                    }
                    continue;
                };
                i += 1;
                let Some(key) = key else { continue };
                // The generic String deserializer also accepts dates and
                // decimals. Recovery must apply the same types as keys_in.
                match recovered_setting_value(raw).as_ref().and_then(text_setting) {
                    Some(value) => {
                        key.set(&mut config, value);
                        read_any = true;
                    }
                    None => {
                        unreadable.insert(line);
                    }
                }
            }
            // A value with no name, or a string left open.
            Piece::Value(_) | Piece::Broken => {
                unreadable.insert(line);
            }
        }
    }
    if !read_any {
        return None;
    }
    Some(Salvage {
        config,
        unreadable_lines: unreadable.into_iter().collect(),
    })
}

/// `text` without the settings written with nothing after their colon, or `None` if it has none.
/// A setting has nothing after its colon when the next thing in the file is another setting's
/// name, a closing bracket, a node (`library{`, which no setting's value is), or the end of the
/// file.
pub(super) fn without_empty_settings(text: &str) -> Option<String> {
    // Try the whole document with only the empty fields removed. Strings
    // can span lines, so their contents must stay opaque during this pass.
    let (pieces, discard) = split_settings(text, true);
    if discard {
        return None;
    }
    let mut cut: Vec<(usize, usize)> = Vec::new();
    let body = settings_body(&pieces);
    for (i, &(_, piece)) in body.iter().enumerate() {
        let Piece::Name(name) = piece else { continue };
        let empty = match body.get(i + 1).map(|&(_, next)| next) {
            None | Some(Piece::Name(_) | Piece::Close) => true,
            Some(Piece::Value(_)) => node_follows(body, i + 2),
            _ => false,
        };
        if !empty {
            continue;
        }
        // The name is a slice of the original document.
        let start = name.as_ptr() as usize - text.as_ptr() as usize;
        let (end, _) = setting_colon(text.as_bytes(), start + name.len())?;
        cut.push((start, end));
    }
    if cut.is_empty() || ambiguous_settings_body(body) {
        return None;
    }
    let mut kept = String::with_capacity(text.len());
    let mut from = 0;
    for (start, end) in cut {
        kept.push_str(&text[from..start]);
        from = end;
    }
    kept.push_str(&text[from..]);
    Some(kept)
}

/// What could be read of a settings file that does not parse.
#[derive(Debug)]
pub(super) struct Salvage {
    pub(super) config: AppConfig,
    /// The lines (from 1) holding something that could not be read, in order.
    pub(super) unreadable_lines: Vec<usize>,
}

/// One piece of a settings document during recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    /// `{` or `[`.
    Open(char),
    /// `}` or `]`.
    Close,
    /// A name and its colon (`omdb_api_key:`); a quoted name keeps its quotes.
    Name(&'a str),
    /// A quoted string (quotes included) or a bare word.
    Value(&'a str),
    /// A string with no closing quote on its line.
    Broken,
}

/// The pieces of `text`, each with its line (from 1). Comments (`#` to the end of the line) and
/// commas are left out; a string with no closing quote on its line ends there, as `Broken`.
fn settings_pieces(text: &str) -> Vec<(usize, Piece<'_>)> {
    // A wrong type in one field can leave the document structurally valid.
    // Keep complete strings and the values of parser-verified anchors when
    // recovering the other fields. Shared references are rejected earlier.
    if settings_document(text).is_ok() {
        let (mut pieces, _) = split_settings(text, true);
        pieces.retain(|(_, piece)| !matches!(piece, Piece::Value(raw) if raw.starts_with('&')));
        // AXON permits single quotes around attribute and group names.
        // Keep literal values intact and use only parser-verified names.
        for i in 0..pieces.len() {
            let node = node_follows(&pieces, i + 1);
            let token = match &mut pieces[i].1 {
                Piece::Name(name) => name,
                Piece::Value(name) if node => name,
                _ => continue,
            };
            if let Some(name) = token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
                *token = name;
            }
        }
        return pieces;
    }
    // Last-resort salvage still recovers the next line after a damaged quote.
    split_settings(text, false).0
}

/// Match the AXON reader's whitespace and comments between an attribute
/// name and its colon. A discard is a separate token, never a comment.
fn setting_colon(bytes: &[u8], mut at: usize) -> Option<(usize, usize)> {
    let mut lines = 0;
    loop {
        match bytes.get(at)? {
            b':' => return Some((at + 1, lines)),
            b' ' | b'\t' | b'\r' => at += 1,
            b'\n' => {
                lines += 1;
                at += 1;
            }
            b'#' if bytes.get(at + 1) != Some(&b'_') => {
                at += bytes[at..].iter().position(|&b| b == b'\n')?;
            }
            _ => return None,
        }
    }
}

fn split_settings(text: &str, multiline: bool) -> (Vec<(usize, Piece<'_>)>, bool) {
    let bytes = text.as_bytes();
    let mut pieces = Vec::new();
    let mut discard = false;
    let mut line = 1;
    let mut i = 0;
    while i < bytes.len() {
        // AXON raw strings may contain quotes, colons, comments and newlines.
        // The closing quote must be followed by the opening number of hashes.
        if bytes[i] == b'r' {
            let start = i;
            let mut quote = start + 1;
            while bytes.get(quote) == Some(&b'#') {
                quote += 1;
            }
            if bytes.get(quote) == Some(&b'"') {
                let terminator = format!("\"{}", &text[start + 1..quote]);
                let body = quote + 1;
                let Some(end) = text[body..].find(&terminator) else {
                    pieces.push((line, Piece::Broken));
                    break;
                };
                i = body + end + terminator.len();
                let raw = &text[start..i];
                pieces.push((line, Piece::Value(raw)));
                line += raw.bytes().filter(|&b| b == b'\n').count();
                continue;
            }
        }
        match bytes[i] {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' | b',' => i += 1,
            b'#' => {
                // A discard in the document prevents blank-field repair.
                // A literal "#_" inside a quoted value or comment does not.
                discard |= bytes.get(i + 1) == Some(&b'_');
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' | b'[' => {
                pieces.push((line, Piece::Open(bytes[i] as char)));
                i += 1;
            }
            b'}' | b']' => {
                pieces.push((line, Piece::Close));
                i += 1;
            }
            // A date or time (`^2026-11-24T23:10:40Z`), its colons part of it.
            b'^' => {
                let start = i;
                // A zone's closing bracket is part of the literal. Leave any following
                // list terminator for the surrounding settings structure.
                let mut zone_open = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'[' => zone_open = true,
                        b']' if zone_open => zone_open = false,
                        b']' | b' ' | b'\t' | b'\r' | b'\n' | b',' | b'#' | b'}' | b')' => break,
                        _ => {}
                    }
                    i += 1;
                }
                pieces.push((line, Piece::Value(&text[start..i])));
            }
            quote @ (b'"' | b'\'' | b'`') => {
                let start = i;
                let start_line = line;
                i += 1;
                let mut closed = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' if bytes.get(i + 1).is_some_and(|&b| b != b'\n') => i += 2,
                        b'\n' if quote == b'\'' || (!multiline && quote == b'"') => break,
                        b'\n' => {
                            line += 1;
                            i += 1;
                        }
                        b if b == quote => {
                            i += 1;
                            closed = true;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                if !closed {
                    pieces.push((start_line, Piece::Broken));
                    i = i.min(bytes.len());
                    continue;
                }
                let quoted = &text[start..i];
                match setting_colon(bytes, i) {
                    Some((next, skipped)) => {
                        pieces.push((start_line, Piece::Name(quoted)));
                        line += skipped;
                        i = next;
                    }
                    None => pieces.push((start_line, Piece::Value(quoted))),
                }
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b','
                            | b'#'
                            | b'{'
                            | b'}'
                            | b'['
                            | b']'
                            | b':'
                            | b'"'
                    )
                {
                    i += 1;
                }
                if i == start {
                    // A colon with no name before it.
                    pieces.push((line, Piece::Value(&text[i..i + 1])));
                    i += 1;
                    continue;
                }
                let word = &text[start..i];
                match setting_colon(bytes, i) {
                    Some((next, skipped)) => {
                        pieces.push((line, Piece::Name(word)));
                        line += skipped;
                        i = next;
                    }
                    None => pieces.push((line, Piece::Value(word))),
                }
            }
        }
    }
    (pieces, discard)
}

/// A library entry being read by [`salvage_config`].
#[derive(Default)]
struct PartialLibrary {
    name: Option<String>,
    path: Option<String>,
    /// Its path or structure could not be read (and is already listed).
    broken: bool,
}

impl PartialLibrary {
    /// Keep a readable folder under its usual sidebar name if the label was lost.
    fn finish(self, config: &mut AppConfig) -> bool {
        match self.path {
            Some(path) if !self.broken && !path.is_empty() => {
                config.libraries.push(crate::Core::models::LibraryEntry {
                    name: self
                        .name
                        .unwrap_or_else(|| crate::Core::models::library_name(Path::new(&path))),
                    path,
                });
                true
            }
            _ => false,
        }
    }
}

/// Select the single body that follows an optional edition header.
fn settings_body<'p, 'a>(pieces: &'p [(usize, Piece<'a>)]) -> &'p [(usize, Piece<'a>)] {
    if !matches!(
        pieces,
        [(_, Piece::Value("axon")), (_, Piece::Open('{')), ..]
    ) {
        return pieces;
    }
    let mut depth = 0usize;
    for (i, (_, part)) in pieces.iter().enumerate().skip(1) {
        match part {
            Piece::Open(_) => depth += 1,
            Piece::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return &pieces[i + 1..];
                }
            }
            _ => {}
        }
    }
    &[]
}

/// Withhold ambiguous settings. Only the AXON parser may decide the extent of a discard.
pub(super) fn protected_settings(kind: SettingsFile, text: &str, reason: &str) -> bool {
    if reason == "duplicate settings group" {
        return true;
    }
    let expected = match kind {
        SettingsFile::Config => CONFIG_NODE,
        SettingsFile::Keys => KEYS_NODE,
    };
    match settings_document(text) {
        Ok(document) if mixed_settings_layout(&document) => return true,
        Ok(Value::Node(node)) if node.name == expected && node.style == NodeStyle::Brace => {
            // A literal in a valid string is unrelated to a type error in
            // a different field. Never replay an actual discarded value.
            if text.contains("#_") && split_settings(without_bom(text), true).1 {
                return true;
            }
        }
        Ok(_) => return true,
        Err(err) if parser_requires_preservation(&err) || text.contains("#_") => return true,
        Err(_) => {}
    }
    let pieces = settings_pieces(without_bom(text));
    let body = settings_body(&pieces);
    if !matches!(body, [(_, Piece::Value(name)), (_, Piece::Open('{')), ..] if *name == expected) {
        return true;
    }
    ambiguous_settings_body(body)
}

/// An earlier syntax error can mask repeated names in the same scope. Confirm that recovery
/// input has a single root and no competing definitions before choosing any values from it.
fn ambiguous_settings_body(body: &[(usize, Piece<'_>)]) -> bool {
    let mut scopes = Vec::<BTreeSet<&str>>::new();
    let mut groups = BTreeSet::new();
    let mut ended = false;
    for (i, (_, piece)) in body.iter().enumerate() {
        if ended {
            return true;
        }
        match *piece {
            Piece::Open(_) => scopes.push(BTreeSet::new()),
            Piece::Close => {
                scopes.pop();
                ended = scopes.is_empty();
            }
            Piece::Name(name) => {
                // An escaped attribute name could spell the same field as another recovered name.
                if name.contains('\\') {
                    return true;
                }
                let name = name.trim_matches(['"', '\'']);
                if let Some(names) = scopes.last_mut()
                    && !names.insert(name)
                {
                    return true;
                }
            }
            Piece::Value(name)
                if scopes.len() == 1 && node_follows(body, i + 1) && !groups.insert(name) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// How the user is told what of a damaged settings file could not be read: what it was ("line
/// 2 of it", "lines 2, 7 and 8 of it", or, when no line could be pointed to, why the file as a
/// whole does not parse), and what is in use instead, and what the file was rewritten without.
pub(super) fn unread_part(salvage: &Salvage, reason: &str) -> (String, &'static str, &'static str) {
    match salvage.unreadable_lines.as_slice() {
        [] => (
            format!("it as it is ({reason})"),
            "What could be read of it is in use",
            "the file was rewritten",
        ),
        [line] => (
            format!("line {line} of it"),
            "Everything else in it is in use",
            "the file was rewritten without that line",
        ),
        [first @ .., last] => {
            let first: Vec<String> = first.iter().map(ToString::to_string).collect();
            (
                format!("lines {} and {last} of it", first.join(", ")),
                "Everything else in it is in use",
                "the file was rewritten without those lines",
            )
        }
    }
}

/// Readable settings and the lines that need attention after recovery.
pub(super) struct Repair {
    /// The settings read from it.
    pub(super) config: AppConfig,
    /// For the user: what could not be read, and where the original is.
    pub(super) notice: String,
    /// The settings file's text now: the salvaged settings when they were written over it, else
    /// the damaged text. `None` when the file could not be copied aside, so it was left as it is.
    pub(super) on_disk: Option<String>,
}

/// Copies a damaged settings file aside and writes the settings read from it back over it, so
/// the file parses from then on. Without a copy aside it is left as it is. `changed` words the
/// notice for a file that changed while the app ran.
pub(super) fn repair_damaged(
    path: &Path,
    kind: SettingsFile,
    damaged: String,
    reason: &str,
    salvage: Salvage,
    changed: bool,
) -> Repair {
    let (what, in_use, rewritten) = unread_part(&salvage, reason);
    let opening = if changed {
        format!(
            "The {} was changed, but KinoChest cannot read {what}",
            kind.lower()
        )
    } else {
        format!(
            "{} {}: KinoChest cannot read {what}",
            kind.label(),
            path.display()
        )
    };
    let backup = match check_revision(path, Some(&damaged)).and_then(|()| {
        write_backup(path, "unreadable", damaged.as_bytes()).map_err(|err| err.to_string())
    }) {
        Ok(backup) => backup,
        Err(err) => {
            return Repair {
                config: salvage.config,
                notice: format!(
                    "{opening}. {in_use}; the file could not be copied aside ({err}), so it was left as it is."
                ),
                on_disk: None,
            };
        }
    };
    let written = kind.text_for(&salvage.config).and_then(|text| {
        write_settings_revision(path, Some(&damaged), None, &text, || Ok(()))?;
        Ok(text)
    });
    match written {
        Ok(text) => Repair {
            config: salvage.config,
            notice: format!(
                "{opening}. {in_use}, and {rewritten}; the original was saved as {}.",
                backup.display()
            ),
            on_disk: Some(text),
        },
        Err(err) => Repair {
            config: salvage.config,
            notice: format!(
                "{opening}. {in_use}; the original was saved as {}, but rewriting the file failed ({err}).",
                backup.display()
            ),
            on_disk: Some(damaged),
        },
    }
}

pub(super) fn parser_requires_preservation(error: &serde_axon::Error) -> bool {
    use serde_axon::Category;
    matches!(
        error.category(),
        Category::UnsupportedProfileFeature
            | Category::UnknownReference
            | Category::ResourceLimitExceeded
            | Category::DuplicateKey
            | Category::DuplicateAnchor
            | Category::DuplicateSetElement
    )
}
