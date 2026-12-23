//! The only path from a reviewed selection to the Recycle Bin. Nothing is ever deleted outright.
use crate::Core::{deletion::FileOutcome, media_identity};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// What Delete's messages call the place deleted files go.
pub(crate) const RECYCLE_BIN: &str = "Recycle Bin";

/// Moves files and folders (with everything in them) to the Recycle Bin (the Trash, on the other
/// systems this builds on for testing), in one operation, so Windows can put them all back with
/// one Undo. None is ever deleted outright: one the Recycle Bin will not take (on a drive it does
/// not cover, say) stays where it is, with the reason. One that was not there to start with is
/// said to be missing. Blocking: call it from [`in_background`].
pub(crate) fn move_to_recycle_bin(
    root: &Path,
    root_id: &str,
    paths: &[PathBuf],
    identities: &HashMap<PathBuf, media_identity::Identity>,
) -> Vec<(PathBuf, FileOutcome)> {
    // All selected videos, including those covered by a whole folder, must
    // still be the same objects that were inspected before confirmation.
    if !paths.iter().all(|p| identities.contains_key(p))
        || identities
            .iter()
            .any(|(path, id)| !id.unchanged(root, path))
        || media_identity::root_id(root).as_deref() != Some(root_id)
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
    let to_move = paths;
    let failure = if to_move.is_empty() {
        None
    } else {
        trash::delete_all(to_move).err().map(|err| match err {
            trash::Error::Os { description, .. } | trash::Error::Unknown { description } => {
                description
            }
            trash::Error::CouldNotAccess { .. } | trash::Error::CanonicalizePath { .. } => {
                "the file could not be reached".to_string()
            }
            other => format!("{other:?}"),
        })
    };
    // Absence after a failed batch is ambiguous, especially on a sleeping NAS.
    let same_drive = media_identity::root_id(root).as_deref() == Some(root_id);
    paths
        .iter()
        .map(|path| {
            let outcome = match (failure.as_ref(), std::fs::symlink_metadata(path)) {
                (Some(reason), _) => FileOutcome::Failed(reason.clone()),
                (None, _) if !same_drive => FileOutcome::Failed(
                    "The library drive changed or went offline. Check the Recycle Bin and rescan."
                        .into(),
                ),
                (None, Ok(_)) => FileOutcome::Failed("the item is still present".into()),
                (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound && root.is_dir() => {
                    FileOutcome::Moved
                }
                (None, Err(e)) => FileOutcome::Failed(format!("could not confirm the move: {e}")),
            };
            (path.clone(), outcome)
        })
        .collect()
}
