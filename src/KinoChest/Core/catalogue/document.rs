//! A library's document: the text written for it, and the records read back from it.
use super::*;

/// The last second an AXON 2026 date-time can show (9999-12-31T23:59:59Z).
const LAST_DATE_TIME: u64 = 253_402_300_799;

/// The comment at the top of a library's document in the catalogue folder.
pub(super) const LIVE_COMMENT: [&str; 4] = [
    "KinoChest's catalogue of one library: every video in the folder below (path), what each",
    "was found to be, and which have been watched. Times are in UTC.",
    "KinoChest replaces this file whenever it saves the library, so edit it only while",
    "KinoChest is closed.",
];

/// A video's node in a library document, for each kind of [`AxonCatalogRecord`] (the variant,
/// as `serde_axon` names the node it writes).
const RECORD_NODES: [(&str, &str); 2] = [("Movie", "movie"), ("TvSeriesEpisode", "episode")];

/// The fields a library document writes as date-times in UTC, under shorter names: (the field,
/// its name in the document). The file's modification time is the fingerprint's `modified`.
const TIME_FIELDS: [(&str, &str); 6] = [
    ("last_lookup_unix_secs", "last_lookup"),
    ("imdb_rated_unix_secs", "imdb_rated"),
    ("imdb_listed_unix_secs", "imdb_listed"),
    ("collection_checked_unix_secs", "collection_checked"),
    ("scores_checked_unix_secs", "scores_checked"),
    ("added_unix_secs", "added"),
];

const DETAILS: &str = "details";

const FINGERPRINT: &str = "fingerprint";

/// What a library document holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LibraryDocument {
    /// The library's folder, as it was written.
    pub path: String,
    pub root_identity: String,
    pub entries: BTreeMap<String, AxonCatalogRecord>,
}

impl LibraryDocument {
    // Before transferring a library, check its records just as we would
    // when opening it, without needing access to the original drive.
    pub(super) fn check_records(&self, folder: &Path) -> Result<(), String> {
        parallel::try_project(
            self.entries.iter(),
            128,
            |(file, record)| {
                check_record(folder, file, record).map_err(|_| {
                    format!("The record for “{file}” does not match its place in the library.")
                })
            },
            |check| check,
        )
    }
}

/// Core AXON Next, with room for the values of a very large library in one document.
pub(crate) fn document_options() -> serde_axon::Options {
    let mut options = serde_axon::Options::default();
    options.limits.max_input = LARGEST_FILE as usize;
    options.limits.max_values = 1 << 28;
    options.limits.max_container = 1 << 26;
    options
}

/// A field's name in a library document.
fn document_field(field: &str) -> &str {
    TIME_FIELDS
        .iter()
        .find(|(stored, _)| *stored == field)
        .map_or(field, |(_, written)| *written)
}

/// A field's name as the app keeps it, for its name in a library document.
fn stored_field(written: &str) -> &str {
    TIME_FIELDS
        .iter()
        .find(|(_, name)| *name == written)
        .map_or(written, |(stored, _)| *stored)
}

/// A field's value as a library document spells it: a time as a date-time in UTC, anything
/// else as `serde_axon` spells it.
fn field_text(field: &str, value: &Value) -> Result<String, String> {
    if TIME_FIELDS.iter().any(|(stored, _)| *stored == field) {
        let secs = match value {
            Value::Int(secs) => secs.parse::<u64>().ok(),
            _ => None,
        }
        .ok_or("A video's time is not a number of seconds.")?;
        return spelled(&axon_store::stored_time(secs));
    }
    spelled(value)
}

/// The file's modification time as a date-time in UTC, to the nanosecond.
fn modified_time(secs: u64, nanos: u32) -> Value {
    let mut value = axon_store::utc_date_time(secs);
    if let Value::Temporal(Temporal::DateTime(moment)) = &mut value {
        moment.time.nanosecond = nanos;
    }
    value
}

/// A fingerprint's lines: the size, the modification time (`null` when it is unknown, the
/// number of seconds past the last date AXON can show), and the file's object number if known.
fn fingerprint_fields(
    fingerprint: &FileFingerprint,
) -> Result<Vec<(&'static str, String)>, String> {
    let FileFingerprint {
        size_bytes,
        modified_unix_secs: secs,
        modified_subsec_nanos: nanos,
        object,
    } = *fingerprint;
    if nanos >= 1_000_000_000 {
        return Err("A video has an invalid file modification time.".into());
    }
    let mut fields = vec![("size_bytes", size_bytes.to_string())];
    if secs == 0 && nanos == 0 {
        fields.push(("modified", spelled(&Value::Null)?));
    } else if secs <= LAST_DATE_TIME {
        fields.push(("modified", spelled(&modified_time(secs, nanos))?));
    } else {
        fields.push(("modified", secs.to_string()));
        if nanos != 0 {
            fields.push(("modified_subsec_nanos", nanos.to_string()));
        }
    }
    if let Some([volume, file]) = object {
        let pair = Value::Tuple(vec![
            Value::Int(volume.to_string()),
            Value::Int(file.to_string()),
        ]);
        fields.push(("object", spelled(&pair)?));
    }
    Ok(fields)
}

/// A video's node at nesting 1: where it is in the library (`file`), its fields in the order
/// the app keeps them, then its `details` and its file's `fingerprint` as nodes of their own,
/// each part set off by a blank line.
fn write_record(out: &mut String, file: &str, record: &AxonCatalogRecord) -> Result<(), String> {
    let fail = |e: serde_axon::Error| format!("AXON serialization failed: {e}");
    let Value::Node(node) = serde_axon::to_value(record).map_err(fail)? else {
        return Err("A video was not written as a node.".into());
    };
    let name = RECORD_NODES
        .iter()
        .find(|(variant, _)| *variant == node.name)
        .map(|(_, name)| *name)
        .ok_or("A video is of a kind KinoChest cannot write.")?;
    let mut fields = vec![("file", spelled(&Value::String(file.to_owned()))?)];
    let mut details = Vec::new();
    for (field, value) in &node.attributes {
        match (field.as_str(), value) {
            (DETAILS, Value::Map(entries)) => {
                for (name, value) in entries {
                    let Value::String(name) = name else {
                        return Err("A video's details are not named.".into());
                    };
                    details.push((name.as_str(), spelled(value)?));
                }
            }
            (DETAILS, _) => return Err("A video's details are not a map.".into()),
            (FINGERPRINT, _) => {}
            _ => fields.push((document_field(field), field_text(field, value)?)),
        }
    }
    new_line(out, 1);
    out.push_str(name);
    out.push('{');
    write_attributes(out, 2, &fields);
    out.push('\n');
    write_node(out, 2, DETAILS, &details);
    out.push('\n');
    write_node(
        out,
        2,
        FINGERPRINT,
        &fingerprint_fields(record.fingerprint())?,
    );
    new_line(out, 1);
    out.push('}');
    Ok(())
}

fn write_records<'a>(
    out: &mut String,
    rows: impl Iterator<Item = (&'a String, &'a AxonCatalogRecord)>,
) -> Result<(), String> {
    for (file, record) in rows {
        out.push('\n');
        write_record(out, file, record)?;
    }
    Ok(())
}

/// A library document's text: the AXON 2026 header, `comment`, then the `kinochest/library` node
/// with the schema this release writes, the library's folder and drive identity, and a node for
/// each video in key order, a blank line before each, so the text changes only where the
/// catalogue does.
pub(crate) fn library_text<'a>(
    path: &str,
    root_identity: &str,
    entries: impl ExactSizeIterator<Item = (&'a String, &'a AxonCatalogRecord)>,
    comment: &[&str],
) -> Result<String, String> {
    let mut out = String::with_capacity(512 + entries.len() * 1_400);
    out.push_str(DOCUMENT_HEADER);
    out.push('\n');
    for line in comment {
        out.push_str("# ");
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out.push_str(LIBRARY_NODE);
    out.push('{');
    write_attributes(
        &mut out,
        1,
        &[
            ("schema", SCHEMA.to_string()),
            ("path", spelled(&Value::String(path.to_owned()))?),
            (
                "root_identity",
                spelled(&Value::String(root_identity.to_owned()))?,
            ),
        ],
    );
    // Format directly into the document when working alone. Parallel runs
    // share one text buffer across consecutive videos in each piece. Recheck
    // capacity between batches and append pieces strictly in key order.
    let mut rows = entries;
    let mut batch = Vec::new();
    while rows.len() > 0 {
        let width = rows.len().min(RECORD_BATCH) / 64;
        if width < 2 || crate::Core::resources::local_limit() == 1 {
            write_records(&mut out, rows.by_ref().take(RECORD_BATCH))?;
            continue;
        }
        batch.extend(rows.by_ref().take(RECORD_BATCH));
        for part in parallel::map_ranges(batch.len(), width, |range| {
            let mut text = String::with_capacity(range.len() * 1_400);
            write_records(&mut text, batch[range].iter().copied()).map(|()| text)
        }) {
            out.push_str(&part?);
        }
        batch.clear();
    }
    out.push_str("\n}\n");
    Ok(out)
}

/// A time read from a library document, as Unix seconds: a date or date-time (one with no
/// offset taken as UTC), a whole number of seconds, or `null` for none (0).
fn time_secs(value: &Value) -> Option<u64> {
    match value {
        Value::Null => Some(0),
        Value::Int(secs) => secs.parse().ok(),
        Value::Temporal(temporal) => axon_store::unix_secs_of(temporal),
        _ => None,
    }
}

/// A fingerprint node's lines, as the app keeps them: `size_bytes`, `modified` (a time as for
/// [`time_secs`], with its fraction of a second), `modified_subsec_nanos` (only beside a
/// `modified` without a fraction), and `object`, two whole numbers.
fn fingerprint_value(attributes: Vec<(String, Value)>) -> Option<Value> {
    let mut size = None;
    let mut modified = None;
    let mut extra_nanos = None;
    let mut object = None;
    for (name, value) in attributes {
        match (name.as_str(), value) {
            ("size_bytes", Value::Int(bytes)) => size = Some(bytes),
            ("modified", value) => {
                let nanos = match &value {
                    Value::Temporal(Temporal::DateTime(moment)) => moment.time.nanosecond,
                    _ => 0,
                };
                modified = Some((time_secs(&value)?, nanos));
            }
            ("modified_subsec_nanos", Value::Int(nanos)) => {
                extra_nanos = Some(nanos.parse::<u32>().ok()?)
            }
            ("object", Value::Tuple(pair) | Value::List(pair))
                if pair.len() == 2 && pair.iter().all(|part| matches!(part, Value::Int(_))) =>
            {
                object = Some(pair);
            }
            _ => return None,
        }
    }
    let (secs, mut nanos) = modified?;
    if let Some(extra) = extra_nanos {
        if nanos != 0 {
            return None;
        }
        nanos = extra;
    }
    if nanos >= 1_000_000_000 {
        return None;
    }
    let named = |name: &str| Value::String(name.to_owned());
    let mut map = vec![
        (named("size_bytes"), Value::Int(size?)),
        (named("modified_unix_secs"), Value::Int(secs.to_string())),
    ];
    if nanos != 0 {
        map.push((
            named("modified_subsec_nanos"),
            Value::Int(nanos.to_string()),
        ));
    }
    if let Some(pair) = object {
        map.push((named("object"), Value::Tuple(pair)));
    }
    Some(Value::Map(map))
}

/// A video read from its node (see [`write_record`]): where it is in the library and its record.
/// A field of the wrong kind is refused rather than converted, and so is anything the app does
/// not know, so no reading of a damaged node can silently lose or change what it holds.
fn record_from(value: Value) -> Result<(String, AxonCatalogRecord), String> {
    let not_a_video = || "Something in the library is not a movie or an episode.".to_string();
    let Value::Node(node) = value else {
        return Err(not_a_video());
    };
    let Node {
        name,
        style,
        mut attributes,
        children,
    } = *node;
    let variant = RECORD_NODES
        .iter()
        .find(|(_, written)| *written == name)
        .map(|(variant, _)| *variant)
        .filter(|_| style == NodeStyle::Brace)
        .ok_or_else(not_a_video)?;
    let file = attributes
        .iter_mut()
        .find(|(name, _)| name == "file")
        .and_then(|(_, value)| match value {
            Value::String(file) => Some(std::mem::take(file)),
            _ => None,
        })
        .ok_or("A movie or an episode does not give its file.")?;
    let invalid = || {
        format!(
            "The record for “{file}” has a field that is missing, unknown or of the wrong kind."
        )
    };
    let mut fields = Vec::with_capacity(attributes.len() + 2);
    for (name, value) in attributes {
        if name == "file" {
            continue;
        }
        let stored = stored_field(&name);
        if stored != name {
            match time_secs(&value).ok_or_else(invalid)? {
                0 => {}
                secs => fields.push((stored.to_owned(), Value::Int(secs.to_string()))),
            }
            continue;
        }
        if !matches!(value, Value::String(_) | Value::Bool(_) | Value::Int(_)) {
            return Err(invalid());
        }
        fields.push((name, value));
    }
    let (mut details, mut fingerprint) = (None, None);
    for part in children {
        let Value::Node(part) = part else {
            return Err(invalid());
        };
        let Node {
            name,
            style,
            attributes,
            children,
        } = *part;
        if style != NodeStyle::Brace || !children.is_empty() {
            return Err(invalid());
        }
        match name.as_str() {
            DETAILS if details.is_none() => {
                let mut map = Vec::with_capacity(attributes.len());
                for (name, value) in attributes {
                    if !matches!(value, Value::String(_)) {
                        return Err(invalid());
                    }
                    map.push((Value::String(name), value));
                }
                details = Some(Value::Map(map));
            }
            FINGERPRINT if fingerprint.is_none() => {
                fingerprint = Some(fingerprint_value(attributes).ok_or_else(invalid)?);
            }
            _ => return Err(invalid()),
        }
    }
    fields.extend(details.map(|details| (DETAILS.to_owned(), details)));
    fields.extend(fingerprint.map(|fingerprint| (FINGERPRINT.to_owned(), fingerprint)));
    let node = Node {
        name: variant.to_owned(),
        style: NodeStyle::Brace,
        attributes: fields,
        children: Vec::new(),
    };
    let record =
        AxonCatalogRecord::deserialize(Value::Node(Box::new(node))).map_err(|_| invalid())?;
    Ok((file, record))
}

/// Parse the whole AXON document once, including the library header. The
/// caller either builds the catalogue or checks each child against its source.
fn parse_document(text: &str) -> Result<(String, String, Vec<Value>), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value = serde_axon::from_str_value_with(text, document_options()).map_err(|err| {
        format!(
            "It is not valid AXON Next ({}).",
            axon_store::parse_fault(&err)
        )
    })?;
    let not_a_library = || "It is not a KinoChest library catalogue.".to_string();
    let Value::Node(node) = value else {
        return Err(not_a_library());
    };
    if node.name != LIBRARY_NODE || node.style != NodeStyle::Brace {
        return Err(not_a_library());
    }
    let Node {
        attributes,
        children,
        ..
    } = *node;
    let (mut schema, mut path, mut root_identity) = (None, None, None);
    for (name, value) in attributes {
        match (name.as_str(), value) {
            ("schema", Value::Int(number)) => schema = Some(number),
            ("path", Value::String(text)) => path = Some(text),
            ("root_identity", Value::String(text)) => root_identity = Some(text),
            _ => {
                return Err(
                    "Its library node has a setting that is unknown or of the wrong kind.".into(),
                );
            }
        }
    }
    let schema = schema
        .and_then(|number| number.parse::<u64>().ok())
        .filter(|&number| number > 0)
        .ok_or("It has no valid schema number.")?;
    if schema > u64::from(SCHEMA) {
        return Err(format!(
            "It was written by a newer version of KinoChest (schema {schema})."
        ));
    }
    let path = path
        .filter(|path| !path.is_empty() && !path.contains('\0'))
        .ok_or("It does not give its library's folder (path).")?;
    let root_identity =
        root_identity.ok_or("It does not give its drive's identity (root_identity).")?;
    Ok((path, root_identity, children))
}

/// A fast path for the layout emitted by library_text. This only finds
/// candidate slices. The same Core AXON parser must accept the header and
/// each complete child. Never publish a partial result. On any uncertainty
/// the caller discards its local state and uses the full document parser,
/// including its original diagnostics and support for hand-edited layouts.
pub(super) struct FormattedLibrary<'a> {
    pub(super) path: String,
    pub(super) identity: String,
    body: &'a str,
}

impl<'a> FormattedLibrary<'a> {
    // Keep the combined value count within the whole document's limits
    // even if a hand edit puts many values into an individual child.
    const HEADER_BYTES: usize = 64 * 1024;
    const ROW_VALUES: usize = 128;
    const BATCH_BYTES: usize = 1024 * 1024;

    pub(super) fn open(text: &'a str) -> Option<Self> {
        if text.len() < 32 * 1024 || text.len() > document_options().limits.max_input {
            return None;
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let payload = text.strip_suffix("\n}\n")?;
        let first = payload
            .as_bytes()
            .get(..payload.len().min(Self::HEADER_BYTES))?
            .windows(4)
            .position(|s| s == b"\n\n  ")?;
        let (prefix, body) = payload.split_at(first);
        // Only the writer's ordinary line comments and exact attribute
        // layout qualify. In particular a discard or a nested node must
        // never consume the first child when it is put back.
        let comments: Vec<_> = prefix
            .strip_prefix(DOCUMENT_HEADER)?
            .strip_prefix('\n')?
            .lines()
            .map_while(|line| line.strip_prefix("# "))
            .collect();
        let header = format!("{prefix}\n}}\n");
        let (path, identity, children) = parse_document(&header).ok()?;
        if !children.is_empty()
            || library_text(&path, &identity, std::iter::empty(), &comments).ok()? != header
        {
            return None;
        }
        Some(Self {
            path,
            identity,
            body,
        })
    }

    /// Pair up to 256 slices with caller-supplied context in document order.
    /// Stop after the slice that reaches the byte budget. The caller keeps
    /// the iterator, and workers return only the projection needed for this pass.
    fn visit<C: Sync, T: Send>(
        &self,
        mut context: impl Iterator<Item = C>,
        prepare: impl Fn(&C, String, AxonCatalogRecord) -> T + Sync,
        mut accept: impl FnMut(T) -> Option<()>,
    ) -> Option<()> {
        let mut options = document_options();
        let max_rows = ((options.limits.max_values - Self::HEADER_BYTES) / Self::ROW_VALUES)
            .min(options.limits.max_container);
        options.limits.max_values = Self::ROW_VALUES;
        // The surrounding library occupies one nesting level. Unusual
        // nesting is best handled by the original parser on the caller.
        options.limits.max_depth = (options.limits.max_depth - 1).min(8);
        let mut slices = self.body.split_inclusive("\n  }");
        let mut count = 0;
        let mut batch = Vec::with_capacity(RECORD_BATCH);
        loop {
            let mut bytes = 0;
            for part in slices.by_ref().take(RECORD_BATCH) {
                count += 1;
                if count > max_rows
                    || !(part.starts_with("\n\n  movie{\n") || part.starts_with("\n\n  episode{\n"))
                    || !part.ends_with("\n  }")
                {
                    return None;
                }
                batch.push((part, context.next()?));
                bytes += part.len();
                if bytes >= Self::BATCH_BYTES {
                    break;
                }
            }
            if batch.is_empty() {
                return (count > 0).then_some(());
            }
            // Deliver records directly from each worker's buffer. A short
            // batch or a lone reader can hand off each row as it is decoded.
            parallel::try_project(
                batch.iter(),
                32,
                |(part, context)| {
                    let node = serde_axon::from_str_value_with(part, options).ok()?;
                    let (key, row) = record_from(node).ok()?;
                    // A literal "#_" in a filename or title is harmless. For
                    // these rare slices prove it was data by reproducing the
                    // exact bytes. Discard syntax still takes the full parser.
                    if part.contains("#_") {
                        let mut written = String::from("\n");
                        write_record(&mut written, &key, &row).ok()?;
                        if written != *part {
                            return None;
                        }
                    }
                    Some(prepare(context, key, row))
                },
                |item| item.and_then(&mut accept).ok_or(()),
            )
            .ok()?;
            batch.clear();
        }
    }

    // The same path checks apply to full loads and to consumers which only
    // need a projection. Share one set of folded names across every batch.
    fn checked<T: Send>(
        &self,
        project: impl Fn(String, AxonCatalogRecord) -> T + Sync,
        mut accept: impl FnMut(T) -> Option<()>,
    ) -> Option<()> {
        let mut seen = HashSet::new();
        self.visit(
            std::iter::repeat(()),
            |_, key, row| {
                let folded = valid_library_key(&key).then(|| catalog_folder_key(Path::new(&key)));
                (folded, project(key, row))
            },
            |(folded, value)| {
                if !seen.insert(folded?) {
                    return None;
                }
                accept(value)
            },
        )
    }

    fn read(self) -> Option<LibraryDocument> {
        self.read_for(None).map(|(document, _)| document)
    }

    /// Local loads can check a record's location while the worker still
    /// owns it. Imports may be for a different folder. Leave those paths
    /// to the importer. A failed check must not mask a later parse error.
    pub(super) fn read_for(self, folder: Option<&Path>) -> Option<(LibraryDocument, bool)> {
        let mut entries = BTreeMap::new();
        let mut checked = folder.is_some();
        self.checked(
            |key, row| {
                let valid = folder.is_none_or(|root| check_record(root, &key, &row).is_ok());
                (key, row, valid)
            },
            |(key, row, valid)| {
                checked &= valid;
                entries.insert(key, row);
                Some(())
            },
        )?;
        let document = LibraryDocument {
            path: self.path,
            root_identity: self.identity,
            entries,
        };
        Some((document, checked))
    }

    pub(super) fn posters(&self) -> Option<BTreeSet<(PosterKind, String)>> {
        let mut posters = BTreeSet::new();
        self.checked(
            |_, row| {
                let url = row.poster_url().trim();
                (!url.is_empty()).then(|| (row.poster_kind(), url.to_owned()))
            },
            |item| {
                if let Some(poster) = item {
                    posters.insert(poster);
                }
                Some(())
            },
        )?;
        Some(posters)
    }

    pub(super) fn records_in_place(&self) -> bool {
        let folder = Path::new(&self.path);
        self.checked(
            |key, row| check_record(folder, &key, &row).ok(),
            |valid| valid,
        )
        .is_some()
    }

    /// Compare a complete, validated snapshot with the document in place.
    /// An old row is either missing from the snapshot, equal or changed.
    /// Start by counting every incoming key and subtract only the equal
    /// rows. The common duplicate check makes each subtraction unique.
    pub(super) fn changes_since(&self, update: &CatalogUpdate) -> Option<usize> {
        debug_assert!(update.complete);
        let folder = Path::new(&update.library_root);
        let mut changes = update.entries.len();
        self.checked(
            |file, old| {
                check_record(folder, &file, &old).ok()?;
                let next = update
                    .amendments
                    .as_ref()
                    .and_then(|edits| edits.get(&file))
                    .or_else(|| update.entries.get(&file));
                Some((next.is_none(), next == Some(&old)))
            },
            |comparison| {
                let (removed, unchanged) = comparison?;
                changes += usize::from(removed);
                changes -= usize::from(unchanged);
                Some(())
            },
        )?;
        Some(changes)
    }

    fn matches<'b>(
        &self,
        mut rows: impl ExactSizeIterator<Item = (&'b String, &'b AxonCatalogRecord)>,
    ) -> bool {
        // Compare while the decoded row is still on its worker. Even for
        // long plots, only a verdict per video survives until the batch ends.
        self.visit(
            rows.by_ref(),
            |&(expected_key, expected), key, row| key == *expected_key && row == *expected,
            |same| same.then_some(()),
        )
        .is_some()
            && rows.len() == 0
    }
}

/// Reads a library document's text (see [`library_text`]). The header and comments may be there
/// or not, and the layout is free, as AXON's is. Why a document cannot be read is said without
/// quoting it, but for the file of a video it names.
pub(crate) fn read_document(text: &str) -> Result<LibraryDocument, String> {
    if let Some(document) = FormattedLibrary::open(text).and_then(FormattedLibrary::read) {
        return Ok(document);
    }
    read_whole_document(text)
}

pub(super) fn read_whole_document(text: &str) -> Result<LibraryDocument, String> {
    let (path, root_identity, children) = parse_document(text)?;
    let mut entries = BTreeMap::new();
    let mut seen = HashSet::new();
    // Only independent, already framed children can be converted together.
    // Keep one duplicate check across batches and report the first error in
    // the original document order.
    let mut children = children.into_iter();
    while children.len() > 0 {
        let batch = children.by_ref().take(RECORD_BATCH).collect();
        for row in parallel::map_owned(batch, |node| {
            record_from(node).map(|(file, record)| {
                let path = valid_library_key(&file).then(|| catalog_folder_key(Path::new(&file)));
                (file, path, record)
            })
        }) {
            let (file, path, record) = row?;
            if !path.is_some_and(|path| seen.insert(path)) {
                return Err(format!(
                    "The video “{file}” has an invalid path or is listed more than once."
                ));
            }
            entries.insert(file, record);
        }
    }
    Ok(LibraryDocument {
        path,
        root_identity,
        entries,
    })
}

/// The writer visits the validated map in key order. Compare *each* decoded
/// key and record in that same order, rejecting omissions, duplicates and
/// extra rows without building another full catalogue or set of paths.
/// Documents opened from disk still accept hand-edited ordering.
pub(crate) fn verify_save<'a>(
    text: &str,
    path: &str,
    identity: &str,
    entries: impl ExactSizeIterator<Item = (&'a String, &'a AxonCatalogRecord)> + Clone,
) -> Result<(), String> {
    if let Some(library) = FormattedLibrary::open(text)
        && library.path == path
        && library.identity == identity
        && library.matches(entries.clone())
    {
        return Ok(());
    }
    let invalid = |_: String| "The catalogue could not be written as AXON Next.".to_string();
    let mismatch = "The catalogue did not read back as it was written.";
    let (stored_path, stored_identity, children) = parse_document(text).map_err(invalid)?;
    if stored_path != path || stored_identity != identity || children.len() != entries.len() {
        return Err(mismatch.into());
    }
    let mut rows = children.into_iter().zip(entries);
    while rows.len() > 0 {
        let batch = rows.by_ref().take(RECORD_BATCH).collect();
        for same in parallel::map_owned(batch, |(node, (file, record))| {
            record_from(node).map(|(key, value)| key == *file && value == *record)
        }) {
            if !same.map_err(invalid)? {
                return Err(mismatch.into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::catalogue::tests::{library, numbered_catalogue};

    #[test]
    fn a_short_read_stops_decoding_at_the_first_rejected_row() {
        let mut entries = numbered_catalogue(Path::new("Films"), 31).entries;
        entries
            .values_mut()
            .next()
            .unwrap()
            .set_shelf_genre("x".repeat(32 * 1024));
        let text = library_text("Films", "drive", entries.iter(), &[]).unwrap();
        let doc = FormattedLibrary::open(&text).unwrap();
        let decoded = AtomicU64::new(0);
        let mut delivered = 0;
        let result = doc.visit(
            entries.keys(),
            |expected, file, _| {
                decoded.fetch_add(1, Ordering::Relaxed);
                assert_eq!(&file, *expected);
            },
            |()| {
                delivered += 1;
                (delivered < 3).then_some(())
            },
        );
        assert_eq!(result, None);
        assert_eq!(delivered, 3);
        assert_eq!(decoded.into_inner(), 3);
    }

    #[test]
    fn combined_load_checks_preserve_key_order_and_reject_late_duplicates() {
        let folder = Path::new("Films");
        let mut entries = numbered_catalogue(folder, RECORD_BATCH + 3).entries;
        let encode =
            |rows: &Records| library_text("Films", "drive", rows.iter().rev(), &[]).unwrap();
        let good = encode(&entries);
        let read = |text: &str| FormattedLibrary::open(text).unwrap().read_for(Some(folder));
        let (document, checked) = read(&good).unwrap();
        assert!(checked);
        assert_eq!(document.entries, entries);
        let catalogue = Catalogue {
            folder: "catalogue".into(),
            locks: Mutex::default(),
            posters: Mutex::default(),
        };
        let normalized = key(folder).unwrap();
        let file = catalogue.file_for(&normalized);
        let load = |text| catalogue.parse_library(&file, &normalized, folder, text);

        // The first row on disk has the last key. Its error must not
        // supersede a lower key in the next batch or a structural error.
        entries
            .values_mut()
            .next()
            .unwrap()
            .set_raw_filename("wrong.mkv".into());
        entries
            .values_mut()
            .next_back()
            .unwrap()
            .set_file_path("outside.mkv".into());
        let invalid = encode(&entries);
        let (document, checked) = read(&invalid).unwrap();
        assert!(!checked);
        assert_eq!(document, read_document(&invalid).unwrap());
        let expected = document.check_records(folder).unwrap_err();
        assert!(expected.contains("Film 00000.mkv"));
        assert_eq!(load(invalid.clone()).unwrap_err(), expected);
        let repeated = invalid.replacen("Film 00000.mkv", "Film 00001.mkv", 1);
        assert!(read(&repeated).is_none());
        let structural = read_whole_document(&repeated).unwrap_err();
        assert_eq!(load(repeated).unwrap_err(), structural);
        assert!(guard(&catalogue.posters).is_empty());
        assert!(load(good).is_ok());
        assert!(guard(&catalogue.posters).contains_key(&file));
    }

    #[test]
    fn grouped_writes_match_individual_nodes_across_worker_and_batch_edges() {
        let folder = Path::new("Films");
        let mut entries = numbered_catalogue(folder, RECORD_BATCH * 2 + 9).entries;
        entries.extend(library(folder, "drive").entries);
        for i in [31, 32, 127, 128, RECORD_BATCH - 1, RECORD_BATCH] {
            entries
                .values_mut()
                .nth(i)
                .unwrap()
                .set_shelf_genre(format!("Œuvre #_{i}\n雪"));
        }
        let encode =
            |n| library_text("Films", "drive", entries.iter().take(n), &LIVE_COMMENT).unwrap();
        let empty = encode(0);
        let mut expected = empty.strip_suffix("\n}\n").unwrap().to_owned();
        for (i, (file, record)) in entries.iter().enumerate() {
            let mut node = String::new();
            write_record(&mut node, file, record).unwrap();
            expected.push('\n');
            expected.push_str(&node);
            let n = i + 1;
            if [1, 127, 128, RECORD_BATCH, RECORD_BATCH + 1, entries.len()].contains(&n) {
                assert_eq!(encode(n), format!("{expected}\n}}\n"));
            }
        }
    }

    #[test]
    fn read_back_pairs_every_slice_with_its_exact_source_before_releasing_it() {
        let entries = numbered_catalogue(Path::new("Films"), RECORD_BATCH + 5).entries;
        let text = library_text("Films", "drive", entries.iter(), &[]).unwrap();
        let doc = FormattedLibrary::open(&text).unwrap();
        let mut rows: Vec<_> = entries.iter().collect();
        let visited = std::cell::Cell::new(0);
        assert!(
            doc.matches(
                rows.iter()
                    .copied()
                    .inspect(|_| visited.set(visited.get() + 1))
            )
        );
        assert_eq!(visited.get(), rows.len());
        // A surplus or missing expected row, an exchange at a batch edge and
        // a correct key paired with another record must each fail validation.
        assert!(!doc.matches(rows.iter().copied().take(rows.len() - 1)));
        rows.push(rows[0]);
        assert!(!doc.matches(rows.iter().copied()));
        rows.pop();
        rows.swap(RECORD_BATCH - 1, RECORD_BATCH);
        assert!(!doc.matches(rows.iter().copied()));
        rows.swap(RECORD_BATCH - 1, RECORD_BATCH);
        rows[RECORD_BATCH].1 = rows[0].1;
        assert!(!doc.matches(rows.into_iter()));
    }

    #[test]
    fn full_snapshot_counts_reordered_rows_and_amendments_across_batch_edges() {
        let folder = Path::new("Films");
        let original = numbered_catalogue(folder, RECORD_BATCH * 2 + 1);
        let text = library_text("Films", "drive", original.entries.iter().rev(), &[]).unwrap();
        let doc = FormattedLibrary::open(&text).unwrap();
        let mut update = CatalogUpdate::full(original.clone());
        assert_eq!(doc.changes_since(&update), Some(0));
        let mut edits = BTreeMap::new();
        for n in [RECORD_BATCH - 1, RECORD_BATCH, RECORD_BATCH + 1] {
            let key = format!("Film {n:05}.mkv");
            let mut row = original.entries[&key].clone();
            row.set_watched(true);
            edits.insert(key, row);
        }
        update.amendments = Some(Arc::new(edits));
        let incoming = Arc::make_mut(&mut update.entries);
        incoming.pop_first();
        incoming.pop_last();
        incoming.extend(library(folder, "drive").entries);
        update.checked_key().unwrap();
        assert_eq!(changed_entries(&original.entries, update.rows()), 7);
        assert_eq!(doc.changes_since(&update), Some(7));

        // A repeated row is invalid even when absent from the new snapshot.
        let last = format!("Film {:05}.mkv", RECORD_BATCH * 2);
        let duplicate = text.replace("Film 00000.mkv", &last);
        let doc = FormattedLibrary::open(&duplicate).unwrap();
        assert_eq!(doc.changes_since(&update), None);
    }

    #[test]
    fn formatted_batches_agree_with_whole_documents_for_load_posters_transfer_and_edits() {
        let folder = Path::new("Été et cinéma");
        let path = folder.to_str().unwrap();
        let mut entries = numbered_catalogue(folder, RECORD_BATCH * 2 + 1).entries;
        entries.extend(library(folder, "drive").entries);
        let (file, row) = entries.iter().nth(RECORD_BATCH).unwrap();
        let mut edit = row.clone();
        edit.set_watched(true);
        edit.set_shelf_genre("Été #_1 / \"Cinéma\" \\\n  }\n\n  movie{\n雪".into());
        let edits = BTreeMap::from([(file.clone(), edit)]);
        let rows = || snapshot_rows(&entries, Some(&edits));
        let mut text = library_text(
            path,
            "drive",
            rows(),
            &["KinoChest", "Télévision #2 / 作品"],
        )
        .unwrap();
        text.insert(0, '\u{feff}');
        let doc = FormattedLibrary::open(&text).unwrap();
        assert!(doc.matches(rows()));
        assert!(!doc.matches(entries.iter()));
        assert!(doc.records_in_place());
        assert_eq!(doc.posters().unwrap(), posters_of(rows()));
        assert_eq!(doc.read().unwrap(), read_whole_document(&text).unwrap());
        verify_save(&text, path, "drive", rows()).unwrap();
    }

    #[test]
    fn formatted_batches_reject_late_duplicates_and_corruption_before_publishing() {
        let entries = numbered_catalogue(Path::new("Films"), RECORD_BATCH + 1).entries;
        let text = library_text("Films", "drive", entries.iter(), &[]).unwrap();
        let last = format!("Film {RECORD_BATCH:05}.mkv");
        for replacement in ["Film 00000.mkv", "../invalid.mkv", "broken\"file.mkv"] {
            let damaged = text.replacen(&last, replacement, 1);
            let doc = FormattedLibrary::open(&damaged).unwrap();
            assert!(!doc.matches(entries.iter()));
            assert!(!doc.records_in_place());
            assert!(doc.posters().is_none());
            assert!(doc.read().is_none());
            assert_eq!(
                read_document(&damaged).unwrap_err(),
                read_whole_document(&damaged).unwrap_err()
            );
        }
    }

    #[test]
    fn edited_layouts_and_discarded_nodes_keep_full_parser_semantics() {
        let entries = numbered_catalogue(Path::new("Films"), 128).entries;
        let text = library_text("Films", "drive", entries.iter(), &[]).unwrap();
        assert!(
            FormattedLibrary::open(&text)
                .unwrap()
                .matches(entries.iter())
        );
        for changed in [
            text.replace("\n", "\r\n"),
            text.replacen("\n  movie{", "\n   movie{", 1),
            text.replacen("\n  movie{", "\n  #_ movie{", 1),
            text.replacen("\n  movie{\n", "\n  movie{\n    #_ skipped{} \n", 1),
            text.replacen("schema:", "schema: 999999 #", 1),
            text.replace("\n  }\n", "\n   }\n"),
        ] {
            assert!(
                FormattedLibrary::open(&changed)
                    .and_then(FormattedLibrary::read)
                    .is_none()
            );
            assert_eq!(read_document(&changed), read_whole_document(&changed));
        }
    }

    #[test]
    fn oversized_single_record_does_not_drop_the_next_batch() {
        let mut entries = numbered_catalogue(Path::new("Films"), 3).entries;
        entries
            .values_mut()
            .next()
            .unwrap()
            .set_shelf_genre("x".repeat(FormattedLibrary::BATCH_BYTES + 1));
        let text = library_text("Films", "drive", entries.iter(), &[]).unwrap();
        let doc = FormattedLibrary::open(&text).unwrap();
        assert!(doc.matches(entries.iter()));
        assert_eq!(doc.read().unwrap().entries, entries);
    }
}
