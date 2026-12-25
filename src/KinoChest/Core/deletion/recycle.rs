//! The only path from a reviewed selection to the Recycle Bin. Nothing is ever deleted outright.
use crate::Core::{deletion::FileOutcome, media_identity};
use std::{
    collections::HashMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// What Delete's messages call the place deleted files go.
pub(crate) const RECYCLE_BIN: &str = "Recycle Bin";

/// Moves files and folders (with everything in them) to the Recycle Bin (the Trash, on the other
/// systems this builds on for testing). The library behind this moves them one by one, so that
/// none can ever be deleted outright: there is no single Undo for all of them in File Explorer,
/// but each can be restored from the Recycle Bin. One that it will not take (a file in use, or on
/// a drive without a Recycle Bin) stays where it is, with the reason, and the others go all the
/// same. Blocking: call it from [`in_background`].
pub(crate) fn move_to_recycle_bin(
    root: &Path,
    root_id: &str,
    paths: &[PathBuf],
    identities: &HashMap<PathBuf, media_identity::Identity>,
) -> Vec<(PathBuf, FileOutcome)> {
    let same_drive = || !root_id.is_empty() && media_identity::check_root(root, root_id).is_ok();
    // All selected videos, including those covered by a whole folder, must
    // still be the same objects that were inspected before confirmation.
    if !paths.iter().all(|p| identities.contains_key(p))
        || identities
            .iter()
            .any(|(path, id)| !id.unchanged(root, path))
        || !same_drive()
    {
        return paths
            .iter()
            .map(|p| {
                (
                    p.clone(),
                    FileOutcome::Failed(
                        "The selection changed. Nothing was moved. Rescan and choose again.".into(),
                    ),
                )
            })
            .collect();
    }
    let failure = if paths.is_empty() {
        None
    } else {
        trash::delete_all(paths).err().map(|err| match err {
            trash::Error::Os { description, .. } | trash::Error::Unknown { description } => {
                description
            }
            trash::Error::CouldNotAccess { .. } | trash::Error::CanonicalizePath { .. } => {
                "the file could not be reached".to_string()
            }
            other => format!("{other:?}"),
        })
    };
    what_became_of(paths, failure.as_deref(), same_drive() && root.is_dir())
}

/// Looks at each item after the move. The library reports one failure for all of them, whichever
/// item met it. An item that is gone was moved, as long as the library's folder is `reachable`:
/// on a drive that went to sleep or was unplugged, everything looks gone.
fn what_became_of(
    paths: &[PathBuf],
    failure: Option<&str>,
    reachable: bool,
) -> Vec<(PathBuf, FileOutcome)> {
    paths
        .iter()
        .map(|path| {
            let outcome = match std::fs::symlink_metadata(path) {
                _ if !reachable => FileOutcome::Unknown,
                Ok(_) => FileOutcome::Failed(failure.unwrap_or("it is still there").to_owned()),
                Err(e) if e.kind() == ErrorKind::NotFound => FileOutcome::Moved,
                Err(e) => FileOutcome::Failed(format!("could not confirm the move: {e}")),
            };
            (path.clone(), outcome)
        })
        .collect()
}

/// What the drive of the library at `folder` is called, if Windows normally has no Recycle Bin
/// for its kind. There are exceptions (a user folder that a company keeps on a server has one),
/// so only the question speaks of it, and Proceed still tries.
#[cfg(windows)]
pub(crate) fn drive_without_bin(folder: &Path) -> Option<&'static str> {
    // A folder on this computer can be a link to one on the network.
    let actual = folder.canonicalize();
    match crate::Core::resources::drive_type(actual.as_deref().unwrap_or(folder)) {
        2 => Some("a removable drive"),
        4 => Some("a network drive"),
        5 => Some("a CD or DVD"),
        6 => Some("a RAM disk"),
        _ => None,
    }
}

#[cfg(not(windows))]
pub(crate) fn drive_without_bin(_: &Path) -> Option<&'static str> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_file_that_stays_does_not_speak_for_the_others() {
        let folder =
            std::env::temp_dir().join(format!("kinochest-became-of-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let paths = [1, 2, 3].map(|n| folder.join(format!("Show S01E0{n}.mkv")));
        // The third is still open in a player. The other two are in the Recycle Bin.
        std::fs::write(&paths[2], b"video").unwrap();
        let reason = "The file is in use.";
        let outcomes = what_became_of(&paths, Some(reason), true);
        assert_eq!(
            outcomes.into_iter().map(|(_, o)| o).collect::<Vec<_>>(),
            [
                FileOutcome::Moved,
                FileOutcome::Moved,
                FileOutcome::Failed(reason.into())
            ]
        );
        // Without a message there is still an answer for each.
        let outcomes = what_became_of(&paths, None, true);
        assert_eq!(outcomes[0].1, FileOutcome::Moved);
        assert_eq!(
            outcomes[2].1,
            FileOutcome::Failed("it is still there".into())
        );
        // A drive that is gone proves nothing.
        for failure in [None, Some(reason)] {
            let outcomes = what_became_of(&paths, failure, false);
            assert!(outcomes.iter().all(|(_, o)| *o == FileOutcome::Unknown));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_network_drive_has_no_recycle_bin() {
        assert_eq!(
            drive_without_bin(Path::new(r"\\no-such-server\films")),
            Some("a network drive")
        );
        let system = std::env::var("SystemDrive").unwrap();
        assert_eq!(drive_without_bin(Path::new(&format!("{system}\\"))), None);
    }
}
