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
use std::path::{Path, PathBuf};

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

// Keep the first observation for a concurrent scan that has already
// committed a move. Otherwise the original path must still name the
// same video when the player accepts the request.
struct PlayerReply {
    result: Launch,
    observed: Option<models::FileFingerprint>,
    recheck: bool,
}

fn hand_off_video(
    folder: &Path,
    path: &Path,
    identity: &str,
    expected: models::FileFingerprint,
    send: impl FnOnce(&Path) -> Launch,
) -> PlayerReply {
    let resolve = || {
        media_identity::check_root(folder, identity)
            .and_then(|()| media_identity::playable(folder, path))
    };
    let target = match resolve() {
        Ok(target) => target,
        Err(err) => {
            return PlayerReply {
                result: if err.kind() == std::io::ErrorKind::NotFound {
                    Launch::Missing
                } else {
                    Launch::Failed(err.to_string())
                },
                observed: None,
                recheck: false,
            };
        }
    };
    let observed = compute_fingerprint(&target);
    if !playback_matches(expected, observed) {
        return PlayerReply {
            result: Launch::Failed("The file has changed. Rescan before playing it.".into()),
            observed,
            recheck: observed.is_some_and(|found| scanner::confirmed_file_change(expected, found)),
        };
    }
    let result = send(&target);
    // Re-resolve the catalogue path. Looking only at the old target
    // misses an in-library link that switched during the launch.
    let still_current = || {
        let Ok(now) = resolve() else {
            return false;
        };
        if now != target {
            return false;
        }
        let Some((before, after)) = observed.zip(compute_fingerprint(&now)) else {
            return false;
        };
        before.content_stamp() == after.content_stamp()
            && before.object.is_none_or(|id| after.object == Some(id))
    };
    let recheck = matches!(result, Launch::Opened) && !still_current();
    PlayerReply {
        result,
        observed,
        recheck,
    }
}

#[test]
fn a_replacement_during_player_handoff_cannot_advance_continue_watching() {
    use std::fs;
    let folder = std::env::temp_dir().join(format!(
        "kinochest-player-change-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&folder).unwrap();
    let path = folder.join("Show.S02E07.mkv");
    let moved = folder.join("Original.mkv");
    fs::write(&path, b"first").unwrap();
    let identity = media_identity::root_id(&folder).unwrap();
    let saved = compute_fingerprint(&path).unwrap();
    let send = |_: &Path| Launch::Opened;
    let reply = hand_off_video(&folder, &path, &identity, saved, send);
    assert!(matches!(reply.result, Launch::Opened) && !reply.recheck);
    let reply = hand_off_video(&folder, &path, &identity, saved, |_| {
        fs::rename(&path, &moved).unwrap();
        fs::write(&path, b"replacement").unwrap();
        Launch::Opened
    });
    assert!(matches!(reply.result, Launch::Opened) && reply.recheck);
    assert_eq!(reply.observed, Some(saved));
    let changed = hand_off_video(&folder, &path, &identity, saved, |_| {
        panic!("replacement launched")
    });
    assert!(matches!(changed.result, Launch::Failed(_)) && changed.recheck);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = folder.join("Linked.mkv");
        symlink(&moved, &link).unwrap();
        let reply = hand_off_video(&folder, &link, &identity, saved, |target| {
            assert_eq!(target, moved.canonicalize().unwrap());
            fs::remove_file(&link).unwrap();
            symlink(&path, &link).unwrap();
            Launch::Opened
        });
        assert!(matches!(reply.result, Launch::Opened) && reply.recheck);
    }
    fs::remove_dir_all(folder).unwrap();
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
    let sent = SentVideo {
        play,
        generation,
        folder,
        identity,
        path,
    };
    let started = in_background(ui, Interactive, move || {
        let reply = hand_off_video(
            &sent.folder,
            &sent.path,
            &sent.identity,
            fingerprint,
            |target| launch(target, false),
        );
        move |ui: &MainWindow| player_replied(ui, &sent, reply)
    });
    if !started {
        app().borrow_mut().pending_plays.finish(play);
    }
}

/// A video on its way to the player, and the library it comes from.
struct SentVideo {
    play: u64,
    generation: u64,
    folder: PathBuf,
    identity: String,
    path: PathBuf,
}

fn player_replied(ui: &MainWindow, sent: &SentVideo, reply: PlayerReply) {
    let PlayerReply {
        result: launched,
        observed,
        recheck,
    } = reply;
    let SentVideo { folder, path, .. } = sent;
    let name = file_name_of(path);
    let key = {
        let rc = app();
        let mut st = rc.borrow_mut();
        let Some((key, expected)) = st.pending_plays.finish_checked(sent.play, observed) else {
            return;
        };
        if st.catalog_generation != sent.generation
            || st.catalog_folder.as_ref() != Some(folder)
            || st.catalog.root_identity != sent.identity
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
    if recheck && library_path(folder, &key) == *path {
        check_library_files(ui, &mut app().borrow_mut());
        if matches!(launched, Launch::Opened) {
            set_status(
                ui,
                "The player opened, but the video could not be verified again. Watched status is unchanged. Rescan the library.",
            );
            return;
        }
    }
    match launched {
        Launch::Opened => {
            let rc = app();
            let mut st = rc.borrow_mut();
            // The user may have hidden extras while the player was starting.
            let name = file_name_of(&library_path(folder, &key));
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
                    format!("Opened {name} in the default media player and marked it as watched.")
                } else {
                    format!("Opened {name} in the default media player.")
                },
            );
        }
        Launch::Asked => set_status(
            ui,
            format!(
                "Windows has no program for this kind of file and asks you to choose one. The watched mark of {name} stays as it is."
            ),
        ),
        Launch::Missing => {
            // The failed launch refers to the old location.
            if library_path(folder, &key) != *path {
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
            set_status(
                ui,
                format!("Could not open {name} in the default media player: {err}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Core::fixtures::movie, ViewModels::session::Session};

    #[test]
    fn only_a_video_that_a_program_has_is_marked_as_watched() {
        let session = Session::start("player-reply");
        let ui = &session.ui;
        let key = "Alien (1979).mkv";
        app()
            .borrow_mut()
            .catalog
            .entries
            .insert(key.into(), movie("Alien", "1979", "8.5", false));
        let refused = || Launch::Failed("the program is missing.".into());
        for (result, watched, says) in [
            (
                Launch::Asked,
                false,
                "Windows has no program for this kind of file",
            ),
            (refused(), false, "Could not open Alien (1979).mkv"),
            (Launch::Opened, true, "and marked it as watched."),
            // What is marked already stays marked.
            (
                Launch::Asked,
                true,
                "The watched mark of Alien (1979).mkv stays",
            ),
            (refused(), true, "Could not open Alien (1979).mkv"),
        ] {
            let sent = {
                let rc = app();
                let mut st = rc.borrow_mut();
                let expected = *st.catalog.entries[key].fingerprint();
                let folder = st.catalog_folder.clone().unwrap();
                SentVideo {
                    play: st.pending_plays.start(key, expected),
                    generation: st.catalog_generation,
                    path: library_path(&folder, key),
                    folder,
                    identity: st.catalog.root_identity.clone(),
                }
            };
            let reply = PlayerReply {
                result,
                observed: None,
                recheck: false,
            };
            player_replied(ui, &sent, reply);
            let said = ui.get_status_text();
            assert!(said.contains(says), "{said}");
            assert_eq!(app().borrow().catalog.entries[key].is_watched(), watched);
            assert!(app().borrow().pending_plays.active.is_empty());
        }
    }
}
