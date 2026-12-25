//! A video's path inside its library, and paths typed or pasted into the search box.
use super::*;

/// Apply the same Windows component rules to catalogue entries, export
/// names and ordinary aliases of verbatim library paths.
#[cfg(any(windows, test))]
pub(crate) fn ordinary_windows_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
    {
        return false;
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(*prefix)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    })
}

/// The ordinary form of a verbatim path: `D:\Films` for `\\?\D:\Films`, and `\\nas\Films` for
/// `\\?\UNC\nas\Films`. None for a path in another form, or one whose components Win32 would
/// read differently without the prefix.
#[cfg(any(windows, test))]
pub(crate) fn ordinary_windows_path(path: &str) -> Option<String> {
    use ordinary_windows_component as ordinary;
    let tail = path.strip_prefix(r"\\?\")?;
    if tail
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\"))
    {
        let share = tail[4..].strip_suffix('\\').unwrap_or(&tail[4..]);
        return (share.contains('\\') && share.split('\\').all(ordinary))
            .then(|| format!(r"\\{share}"));
    }
    if !matches!(tail.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
        return None;
    }
    let rest = &tail[3..];
    let same = rest.is_empty()
        || rest
            .strip_suffix('\\')
            .unwrap_or(rest)
            .split('\\')
            .all(ordinary);
    same.then(|| tail.to_owned())
}

/// Reject an invalid key as a whole. Dropping individual components can silently
/// turn a bad catalogue entry into a different file or the library directory.
pub fn valid_library_key(key: &str) -> bool {
    !key.contains('\0') && key.split('/').all(|part| {
        if part.is_empty() || part == "." || part == ".." {
            return false;
        }
        #[cfg(windows)]
        if !ordinary_windows_component(part) {
            return false;
        }
        matches!(Path::new(part).components().next(), Some(Component::Normal(name)) if name == part)
    })
}

/// Explorer's Copy as path encloses a file in quotes. Do not strip
/// quotation marks from an ordinary title, or turn "" into an empty search.
pub(crate) fn unquote_video_search(query: &str) -> &str {
    let query = query.trim();
    query
        .strip_prefix('"')
        .and_then(|q| q.strip_suffix('"'))
        .filter(|q| video_search_name(q))
        .unwrap_or(query)
}

pub(crate) fn video_search_name(text: &str) -> bool {
    parser::video_extension(Path::new(text.trim_end_matches(['/', '\\'])))
        != parser::VideoExtension::No
}

fn drive_prefix(text: &str) -> bool {
    matches!(text.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
}

/// A path is an identity lookup. A plain filename remains searchable in
/// every folder, and a slash in a title does not turn it into a path.
pub(crate) fn is_video_path_query(query: &str) -> bool {
    let query = unquote_video_search(query);
    (query.contains(['/', '\\']) || drive_prefix(query)) && video_search_name(query)
}

// Use the library's ordinary and extended Windows aliases. Text search's
// Unicode folding can merge distinct paths (for example Straße and Strasse).
fn search_path_key(path: &str) -> String {
    #[cfg(any(windows, test))]
    let key = crate::Core::axon_store::windows_folder_key(path);
    #[cfg(not(any(windows, test)))]
    let key = path.to_lowercase();
    key.replace('\\', "/")
}

/// Resolve against the entire catalogue or review before any view filters.
/// Never fall back to the basename when the pasted path is absent, outside
/// the active library or ambiguous. Do not open or canonicalise user input.
pub(crate) fn pasted_file<K: AsRef<str>>(
    query: &str,
    root: &str,
    keys: impl IntoIterator<Item = K>,
) -> Option<K> {
    let path = unquote_video_search(query);
    if path.ends_with(['/', '\\']) || !is_video_path_query(path) {
        return None;
    }
    let original = path.replace('\\', "/");
    let folded = search_path_key(path);
    let library = search_path_key(root);
    let key = if original.starts_with('/') || drive_prefix(&original) {
        if library.is_empty()
            || (drive_prefix(&original) && original.as_bytes().get(2) != Some(&b'/'))
        {
            return None;
        }
        folded
            .strip_prefix(library.trim_end_matches('/'))?
            .strip_prefix('/')?
    } else {
        folded.as_str()
    };
    if !valid_library_key(key) {
        return None;
    }
    // A case-sensitive folder can contain both Case.mkv and case.mkv.
    // Prefer the exact spelling, otherwise require a single candidate.
    let mut candidate = None;
    let mut ambiguous = false;
    for entry in keys {
        let file = entry.as_ref();
        if file.to_lowercase() != key {
            continue;
        }
        if original
            .strip_suffix(file)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
        {
            return Some(entry);
        }
        ambiguous |= candidate.is_some();
        candidate = Some(entry);
    }
    candidate.filter(|_| !ambiguous)
}

pub fn library_path(folder: &Path, key: &str) -> PathBuf {
    if !valid_library_key(key) {
        return PathBuf::new();
    }
    let mut path = folder.to_path_buf();
    for part in key.split('/') {
        path.push(part);
    }
    path
}
