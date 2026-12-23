//! Play hands a video to the default media player. KinoChest has no playback of its own.
use super::{
    ItemActions, MainWindow, app, details::mark_details_file_missing, in_background,
    saving::queue_record_save, set_status, visibility::check_library_files, watched::set_watched,
};
use crate::Core::{
    background::Kind::Interactive,
    media_identity,
    models::{self, library_path},
    playback::{Launch, launch, playback_matches},
    scanner::{self, compute_fingerprint},
};
use slint::{ComponentHandle, SharedString};
use std::path::Path;

pub(super) fn register(ui: &MainWindow) {
    // Play (see `play_video`).
    {
        let weak = ui.as_weak();
        ui.global::<ItemActions>()
            .on_play(move |record_key: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                play_video(&ui, record_key.as_str());
            });
    }
}

/// A file's name, for messages.
pub(crate) fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Play = hand the file to the operating system's default media player (the app itself has no
/// playback of any kind), and mark the video watched once the player has it. Only a launch that
/// worked marks it, and only if the same library is still open: record keys are paths inside the
/// library, so the same key in another library is another video.
pub(super) fn play_video(ui: &MainWindow, record_key: &str) {
    let (path, folder, generation, identity, fingerprint) = {
        let rc = app();
        let st = rc.borrow();
        let Some(folder) = &st.catalog_folder else {
            return;
        };
        let Some(record) = st.catalog.entries.get(record_key) else {
            return;
        };
        if !models::valid_library_key(record_key) {
            return;
        }
        (
            library_path(folder, record_key),
            folder.clone(),
            st.catalog_generation,
            st.catalog.root_identity.clone(),
            *record.fingerprint(),
        )
    };
    let name = file_name_of(&path);
    set_status(ui, format!("Opening {name} in the default media player…"));
    let play = app()
        .borrow_mut()
        .pending_plays
        .start(record_key, fingerprint);
    let started = in_background(ui, Interactive, move || {
        let mut observed = None;
        let launched = match media_identity::check_root(&folder, &identity)
            .and_then(|()| media_identity::playable(&folder, &path))
        {
            Ok(target) => {
                observed = compute_fingerprint(&target);
                if playback_matches(fingerprint, observed) {
                    launch(&target, false)
                } else {
                    Launch::Failed("The file has changed. Rescan before playing it.".into())
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Launch::Missing,
            Err(e) => Launch::Failed(e.to_string()),
        };
        move |ui: &MainWindow| {
            let key = {
                let rc = app();
                let mut st = rc.borrow_mut();
                let Some((key, expected)) = st.pending_plays.finish_checked(play, observed) else {
                    return;
                };
                if st.catalog_generation != generation
                    || st.catalog_folder.as_ref() != Some(&folder)
                    || st.catalog.root_identity != identity
                    || st
                        .catalog
                        .entries
                        .get(&key)
                        .or_else(|| st.hidden_extras.get(&key))
                        .map(|r| *r.fingerprint())
                        != Some(expected)
                {
                    return;
                }
                key
            };
            match launched {
                Launch::Opened => {
                    let rc = app();
                    let mut st = rc.borrow_mut();
                    // The user may have hidden extras while the player was starting.
                    let name = file_name_of(&library_path(&folder, &key));
                    let marked = if let Some(record) = st.hidden_extras.get_mut(&key) {
                        if record.is_watched() {
                            false
                        } else {
                            record.set_watched(true);
                            queue_record_save(ui, &mut st, &[key.as_str()]);
                            true
                        }
                    } else {
                        set_watched(ui, &mut st, &key, true)
                    };
                    set_status(
                        ui,
                        if marked {
                            format!(
                                "Opened {name} in the default media player and marked it as watched."
                            )
                        } else {
                            format!("Opened {name} in the default media player.")
                        },
                    );
                }
                Launch::Missing => {
                    // The failed launch refers to the old location.
                    if library_path(&folder, &key) != path {
                        set_status(
                            ui,
                            "The file moved before the player opened it. Select Play again.",
                        );
                        return;
                    }
                    mark_details_file_missing(ui, &key);
                    set_status(
                        ui,
                        format!(
                            "File not found: {}. Rescan to update the catalogue.",
                            path.display()
                        ),
                    );
                }
                Launch::Failed(err) => {
                    // An in-place change need not send the folder watcher a
                    // rename. Recheck before offering this episode again.
                    if observed
                        .is_some_and(|found| scanner::confirmed_file_change(fingerprint, found))
                    {
                        check_library_files(ui, &mut app().borrow_mut());
                    }
                    set_status(
                        ui,
                        format!("Could not open {name} in the default media player: {err}"),
                    );
                }
            }
        }
    });
    if !started {
        app().borrow_mut().pending_plays.finish(play);
    }
}
