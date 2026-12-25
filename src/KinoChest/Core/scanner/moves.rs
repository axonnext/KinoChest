//! Videos that moved, were renamed or changed places, paired by the files themselves.
use super::*;

/// Equal sizes and modification times are common in a folder copied as a batch.
/// For a collision, accept only a complete one-to-one change of directory
/// prefix with every relative path unchanged. Partial sets stay unpaired.
pub(super) fn pair_moves<'a>(
    missing: &HashMap<FileFingerprint, Vec<&'a String>>,
    destinations: HashMap<FileFingerprint, Vec<&'a String>>,
) -> HashMap<&'a str, &'a String> {
    fn common_folder_len(keys: &[&String]) -> usize {
        // In sorted order the first and last paths bound the common prefix.
        // Stop at a directory separator, never partway through a name.
        let first = keys[0];
        let last = keys[keys.len() - 1];
        let mut len = 0;
        for (i, (a, b)) in first.bytes().zip(last.bytes()).enumerate() {
            if a != b {
                break;
            }
            if a == b'/' {
                len = i + 1;
            }
        }
        len
    }
    let mut pairs = HashMap::new();
    for (fp, new) in destinations {
        let Some(old) = missing.get(&fp) else {
            continue;
        };
        if old.len() != new.len() {
            continue;
        }
        // A show folder can contain the same filename in several seasons.
        // Preserve the season directories when comparing a complete move.
        if old.len() > 1 {
            let before = common_folder_len(old);
            let after = common_folder_len(&new);
            if old
                .iter()
                .zip(&new)
                .any(|(from, to)| from[before..] != to[after..])
            {
                continue;
            }
        }
        for (from, to) in old.iter().zip(new) {
            pairs.insert(to.as_str(), *from);
        }
    }
    pairs
}

/// File numbers decide moves within a volume, even when all names have
/// changed and many videos share a size and timestamp. Reserve every ID
/// seen on both sides, so a weaker path match cannot steal an exact pair.
/// Multiple names for the same object give no proof of which edits to carry.
pub(super) fn identify_moves<'a>(
    missing: &HashMap<FileFingerprint, Vec<&'a String>>,
    destinations: HashMap<FileFingerprint, Vec<&'a String>>,
    snapshot: &ScanSnapshot,
    observed: &HashMap<&str, Option<FileFingerprint>>,
    mut excluded: HashSet<[u64; 2]>,
) -> HashMap<&'a str, &'a String> {
    if destinations.is_empty() {
        return HashMap::new();
    }
    let mut original = HashMap::new();
    parallel::select(
        missing.values().flatten().copied(),
        128,
        |from| Some((snapshot[from].fingerprint.object?, from)),
        |(id, from)| {
            if original.insert(id, from).is_some() {
                excluded.insert(id);
            }
        },
    );
    let mut present = HashSet::new();
    for id in observed.values().flatten().filter_map(|fp| fp.object) {
        if !present.insert(id) {
            excluded.insert(id);
        }
    }

    let mut pairs = HashMap::new();
    // Complete the ownership and alias indexes before any window starts
    // matching. Only the coordinator changes the set of approved pairs.
    parallel::select(
        destinations.values().flatten().copied(),
        128,
        |to| {
            let fp = observed[to.as_str()]?;
            let id = fp.object?;
            let &from = original.get(&id)?;
            (!excluded.contains(&id) && snapshot[from].fingerprint == fp)
                .then_some((to.as_str(), from))
        },
        |(to, from)| {
            pairs.insert(to, from);
        },
    );
    // Use the complete original groups for cross-volume and ID-less moves.
    // Removing exact pairs first could make unrelated leftovers look unique.
    parallel::select(
        pair_moves(missing, destinations).into_iter(),
        128,
        |(to, from)| {
            let before = snapshot[from].fingerprint;
            let current = observed[to]?;
            if !before.can_move_to(current)
                || before
                    .object
                    .is_some_and(|id| excluded.contains(&id) || present.contains(&id))
                || current
                    .object
                    .is_some_and(|id| excluded.contains(&id) || original.contains_key(&id))
            {
                return None;
            }
            Some((to, from))
        },
        |(to, from)| {
            pairs.insert(to, from);
        },
    );
    pairs
}

/// Match swaps and sequences that reuse names, such as A → B and B → C.
/// Every step requires an unchanged stamp and an unambiguous file ID.
/// An open chain must start at a genuinely missing path and finish at a
/// new one. A single replacement is not evidence for such a move.
pub(super) fn filename_exchanges<'a>(
    snapshot: &'a ScanSnapshot,
    existing: &HashMap<&str, Option<FileFingerprint>>,
    new: &HashMap<&'a str, Option<FileFingerprint>>,
    result: &ScanResult,
) -> (HashMap<&'a str, &'a String>, HashSet<&'a str>) {
    // A rename can temporarily give a file two names. Keep all the
    // possible destinations until we know which paths form one chain.
    let mut sources = HashMap::new();
    let mut shared: HashMap<_, Vec<&str>> = HashMap::new();
    for (key, entry) in snapshot {
        if let Some(id) = entry.fingerprint.object
            && let Some(first) = sources.insert(id, key)
        {
            // A shared ID is evidence of ambiguity. Keep the connection
            // through an occupied path so neither half can refresh alone.
            shared
                .entry(id)
                .or_insert_with(|| vec![first.as_str()])
                .push(key.as_str());
            if existing
                .get(first.as_str())
                .is_some_and(|fp| fp.and_then(|f| f.object) != Some(id))
            {
                sources.insert(id, first);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut aliases = HashSet::new();
    for id in existing
        .values()
        .chain(new.values())
        .flatten()
        .filter_map(|fp| fp.object)
    {
        if !seen.insert(id) {
            aliases.insert(id);
        }
    }
    let source = |fp: FileFingerprint| {
        let id = fp.object?;
        if fp.modified_unix_secs == 0 {
            return None;
        }
        let &from = sources.get(&id)?;
        (snapshot[from].fingerprint == fp).then_some(from)
    };
    let mut edges = HashMap::new();
    parallel::select(
        existing.iter(),
        128,
        |(&key, &fp)| {
            let fp = fp?;
            let (to, old) = snapshot.get_key_value(key)?;
            if fp.object == old.fingerprint.object {
                return None;
            }
            Some((to.as_str(), source(fp)?))
        },
        |(to, from)| {
            edges.insert(to, from);
        },
    );
    let unavailable = |key: &str| match existing.get(key) {
        Some(fp) => fp.and_then(|v| v.object).is_none(),
        None => result.walk_incomplete || result.is_protected(key),
    };
    for (&to, &fp) in new {
        if let Some(fp) = fp
            && let Some(from) = source(fp)
            && (edges.contains_key(from.as_str()) || unavailable(from))
        {
            edges.insert(to, from);
        }
    }
    if edges.is_empty() {
        return Default::default();
    }

    // A duplicate destination breaks the proof for every rename connected
    // to it. A new hard link on its own is still an ordinary addition.
    let mut targets: HashMap<&str, Vec<&str>> = HashMap::new();
    for (&to, &from) in &edges {
        targets.entry(from.as_str()).or_default().push(to);
    }
    let mut blocked = HashSet::new();
    let mut pending = Vec::new();
    let mut gap = false;
    for (&to, &from) in &edges {
        if unavailable(from) {
            gap = true;
            pending.push(from.as_str());
        }
        if (edges.contains_key(from.as_str()) || targets.contains_key(to))
            && (result.linked_targets.contains_key(to)
                || snapshot[from]
                    .fingerprint
                    .object
                    .is_some_and(|id| aliases.contains(&id) || shared.contains_key(&id)))
        {
            pending.push(from.as_str());
        }
    }
    while let Some(key) = pending.pop() {
        if !blocked.insert(key) {
            continue;
        }
        if let Some(id) = snapshot.get(key).and_then(|entry| entry.fingerprint.object)
            && let Some(names) = shared.remove(&id)
        {
            pending.extend(names);
        }
        if let Some(from) = edges.get(key) {
            pending.push(from.as_str());
        }
        if let Some(names) = targets.get(key) {
            pending.extend(names.iter().copied());
        }
    }

    // Walk backwards from new names first. The remaining complete groups
    // are cycles. A single replacement must never count as an exchange.
    let mut exchanges = HashMap::new();
    let mut visited = HashSet::new();
    for &first in new
        .keys()
        .filter(|key| edges.contains_key(**key))
        .chain(edges.keys())
    {
        let mut at = first;
        let mut chain = Vec::new();
        while let Some(&from) = edges.get(at) {
            if blocked.contains(at) || !visited.insert(at) {
                break;
            }
            chain.push((at, from));
            at = from;
            if at == first || (new.contains_key(first) && result.can_remove(at)) {
                exchanges.extend(chain);
                break;
            }
        }
    }
    if gap {
        // A path we could not read has its old file at another name.
        // The unseen file there could be the end of a disconnected prefix.
        // Preserve unmatched sources and partial steps until the gap closes.
        // Independent, verifiable moves and complete groups still proceed.
        for (&to, &from) in &edges {
            if !exchanges.contains_key(to) {
                blocked.insert(from.as_str());
                blocked.insert(to);
            }
        }
        parallel::select(
            snapshot.iter(),
            128,
            |(name, entry)| {
                let id = entry.fingerprint.object?;
                (!seen.contains(&id) && result.can_remove(name)).then_some(name.as_str())
            },
            |name| {
                blocked.insert(name);
            },
        );
    }
    if !blocked.is_empty() {
        // The missing first source can have both an occupied destination
        // and a new alias. That alias is outside the exchange graph, but
        // admitting it now would hide the unique identity on the next scan.
        for (&to, &fp) in new {
            if let Some(from) = fp.and_then(source)
                && blocked.contains(from.as_str())
            {
                blocked.insert(to);
            }
        }
    }
    (exchanges, blocked)
}

/// Only a unique, unchanged file can take its history into a filtered path.
/// Unrelated samples never enter the catalogue or the provider lookup queue.
pub(super) fn moves_into_extras(
    req: &ScanRequest,
    hidden: &HiddenSnapshot,
    verified_root: bool,
    result: &mut ScanResult,
    workers: usize,
) {
    if result.filtered_keys.is_empty()
        || result.cancelled
        || result.walk_incomplete
        || result.folder_missing
    {
        return;
    }
    let used: HashSet<_> = result
        .moved
        .iter()
        .map(|m| &m.from)
        .chain(result.renamed_from.values())
        .collect();
    let mut missing = HashMap::new();
    parallel::select(
        req.snapshot
            .iter()
            .take_while(|_| !req.cancel.load(Ordering::Relaxed)),
        128,
        |(key, entry)| {
            let fp = entry.fingerprint;
            let id = fp.object?;
            (fp.modified_unix_secs != 0 && !used.contains(key) && result.can_remove(key))
                .then_some((id, key, fp))
        },
        |(id, key, fp)| {
            missing
                .entry(id)
                .and_modify(|v| *v = None)
                .or_insert(Some((key, fp)));
        },
    );
    missing.retain(|_, owner| owner.is_some());
    if missing.is_empty() || req.cancel.load(Ordering::Relaxed) {
        return;
    }
    // Exclude other owners and all visible destinations, including links.
    // A unique missing owner must also be the only owner in the snapshot.
    for (key, entry) in &req.snapshot {
        if let Some(id) = entry.fingerprint.object
            && let Some(Some((owner, _))) = missing.get(&id)
            && *owner != key
        {
            missing.remove(&id);
        }
    }
    for fp in hidden
        .values()
        .map(|(fp, _)| fp)
        .chain(result.resolved.iter().map(|(_, row)| row.fingerprint()))
        .chain(result.refreshed.iter().map(|(_, _, fp)| fp))
        .chain(result.deferred_replacements.values())
        .chain(result.moved.iter().map(|m| &m.fingerprint))
    {
        if let Some(id) = fp.object {
            missing.remove(&id);
        }
    }
    if missing.is_empty() {
        return;
    }

    // Keep the drive budget from the walk. Do not publish a move until
    // every window has had a chance to veto an ambiguous destination.
    let probe = |&to: &&String| {
        if req.snapshot.contains_key(to) || result.is_protected(to) {
            return None;
        }
        let path = models::library_path(&req.folder, to);
        let fp = queued_fingerprint(&req.folder, &path, None)?;
        let &(from, old) = missing.get(&fp.object?)?.as_ref()?;
        if old != fp {
            return None;
        }
        let valid = verified_root
            && !hidden.contains_key(to)
            && media_identity::video_links(&path, fp.object) == Some(1)
            && (video_extension(&path) != VideoExtension::Shared
                || matches!(read_video_signature(&path), Ok(true)));
        Some((
            from,
            valid.then(|| MovedEntry {
                from: from.clone(),
                to: to.clone(),
                file_path: path.display().to_string(),
                raw_filename: file_name_of(&path),
                fingerprint: fp,
            }),
        ))
    };
    let mut moves = Vec::new();
    let mut proposed = HashSet::new();
    let mut deferred = BTreeSet::new();
    let mut pace = Pace::for_batches(workers);
    let mut keys = result.filtered_keys.iter();
    while keys.len() > 0 && !req.cancel.load(Ordering::Relaxed) {
        let batch: Vec<_> = keys.by_ref().take(parallel::ROW_BATCH).collect();
        for (from, proposal) in pace.ordered(&batch, &req.cancel, &probe).flatten() {
            if let Some(moved) = proposal
                && proposed.insert(from)
            {
                moves.push(moved);
            } else {
                deferred.insert(from.clone());
            }
        }
    }
    if req.cancel.load(Ordering::Relaxed) {
        return;
    }
    result.deferred_renames.extend(deferred);
    for moved in moves {
        if result.can_remove(&moved.from) {
            result.seen_keys.insert(moved.to.clone());
            result.move_link_counts.insert(moved.to.clone(), 1);
            result.moved.push(moved);
        }
    }
}

enum HiddenMove {
    Keep,
    Defer,
    Rename(Option<FileFingerprint>),
}

fn check_hidden_move(
    req: &ScanRequest,
    result: &ScanResult,
    verified_root: bool,
    from: &str,
    to: &str,
    fp: FileFingerprint,
) -> HiddenMove {
    use HiddenMove::*;
    if !verified_root || !result.absent_from_visible_walk(from) || result.is_protected(to) {
        return Defer;
    }
    let original = models::library_path(&req.folder, from);
    // Distinguish a surviving link from a different sample at the old name.
    // Recheck parents in the worker, after the file has waited in the queue.
    let replacement = match library_parents_present(&req.folder, &original, &req.cancel, None) {
        Some(true) => match fs::symlink_metadata(&original) {
            // Match review's missing-file check. A plain directory proves
            // the file is gone. A broken link or an offline target leaves the
            // rename undecided, so do not add the destination as a new video.
            Ok(meta)
                if meta.is_symlink()
                    && media_identity::playable(&req.folder, &original).is_ok() =>
            {
                return Keep;
            }
            Ok(meta) if !ordinary_entry(&meta) => return Defer,
            Ok(meta) if meta.is_dir() => None,
            Ok(_) if is_sample_or_extra(&original, &req.folder) => {
                let Some(current) = entry_fingerprint(&req.folder, &original, None) else {
                    return Defer;
                };
                if current.object.is_none() {
                    return Defer;
                }
                if current.object == fp.object {
                    return Keep;
                }
                Some(current)
            }
            Ok(_) => return Keep,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Defer,
        },
        Some(false) => None,
        None => return Defer,
    };
    // If the walk saw a file at the source but it has since disappeared,
    // wait for a consistent walk rather than approve a stale review.
    if replacement.is_none() && result.filtered_keys.contains(from) {
        return Defer;
    }
    let path = models::library_path(&req.folder, to);
    if !media_identity::plain_parent(&req.folder, &path) {
        return Defer;
    }
    match media_identity::video_links(&path, fp.object) {
        Some(1) => (),
        Some(_) => return Keep,
        None => return Defer,
    }
    if entry_fingerprint(&req.folder, &path, None) != Some(fp) {
        return Defer;
    }
    Rename(replacement)
}

pub(super) fn moves_from_extras(
    req: &ScanRequest,
    hidden: &HiddenSnapshot,
    verified_root: bool,
    result: &mut ScanResult,
    workers: usize,
) {
    if hidden.is_empty() || result.resolved.is_empty() {
        return;
    }
    let mut sources = HashMap::new();
    for (key, (fp, added)) in hidden {
        if let Some(id) = fp.object {
            sources
                .entry(id)
                .and_modify(|v| *v = None)
                .or_insert(Some((key, *fp, *added)));
        }
    }
    // A surviving visible alias, or two former owners, makes the original
    // viewing history ambiguous even if there is now just one name.
    for entry in req.snapshot.values() {
        if let Some(id) = entry.fingerprint.object {
            sources.remove(&id);
        }
    }
    let mut seen = HashSet::new();
    for (_, row) in &result.resolved {
        if let Some(id) = row.fingerprint().object
            && sources.contains_key(&id)
            && !seen.insert(id)
        {
            sources.remove(&id);
        }
    }
    if sources.is_empty() {
        return;
    }
    let mut rows = std::mem::take(&mut result.resolved);
    let mut deferred = Vec::new();
    let mut pace = Pace::for_batches(workers);
    for (window, batch) in rows.chunks_mut(parallel::ROW_BATCH).enumerate() {
        // Only plausible renames need another disk read. Classify even on
        // cancellation so the remaining candidates do not become additions.
        let mut candidates = Vec::new();
        parallel::select(
            batch.iter().enumerate(),
            128,
            |(i, (to, row))| {
                let fp = *row.fingerprint();
                let &(from, before, added) = sources.get(&fp.object?)?.as_ref()?;
                (!req.snapshot.contains_key(to)
                    && !result.renamed_from.contains_key(to)
                    && fp == before
                    && fp.modified_unix_secs != 0
                    && !result.linked_targets.contains_key(to)
                    && models::valid_library_key(from))
                .then_some((i, from, added))
            },
            |item| candidates.push(item),
        );
        if candidates.is_empty() {
            continue;
        }
        let probe = |&(i, from, _): &(usize, &String, u64)| {
            let (to, row) = &batch[i];
            check_hidden_move(req, result, verified_root, from, to, *row.fingerprint())
        };
        let checks: Vec<_> = pace.ordered(&candidates, &req.cancel, &probe).collect();
        let mut checks = checks.into_iter();
        for (i, from, added) in candidates {
            // ordered stops at cancellation. Defer unverified candidates
            // and keep unrelated completed rows from the visible scan.
            match checks.next().unwrap_or(HiddenMove::Defer) {
                HiddenMove::Keep => (),
                HiddenMove::Defer => deferred.push(window * parallel::ROW_BATCH + i),
                HiddenMove::Rename(replacement) => {
                    let (to, row) = &mut batch[i];
                    if let Some(current) = replacement {
                        result.reused_hidden_paths.insert(from.clone(), current);
                    }
                    result.hidden_sources.insert(from.clone());
                    result.renamed_from.insert(to.clone(), from.clone());
                    result.move_link_counts.insert(to.clone(), 1);
                    row.set_added_unix_secs(added);
                }
            }
        }
    }
    if !deferred.is_empty() {
        let mut deferred = deferred.into_iter().peekable();
        let mut index = 0;
        rows.retain(|_| {
            let keep = deferred.next_if_eq(&index).is_none();
            index += 1;
            keep
        });
    }
    result.resolved = rows;
}
