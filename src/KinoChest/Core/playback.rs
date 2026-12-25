//! What the default media player was asked to open. A play marks its video watched only once the
//! player has accepted it, and only if the same file is still catalogued then.
use crate::Core::{
    merge,
    models::{self, AxonDirectoryCatalog, library_path},
    rematch, shelf,
    shell::{self, Opened},
};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

/// The result of handing a file or folder to the operating system.
pub(crate) enum Launch {
    Opened,
    /// Windows has no program for the file's kind and asks the user to choose one.
    Asked,
    /// The file (or folder) is not there.
    Missing,
    Failed(String),
}

/// Opens `path` with its default application. Blocking: call it from [`in_background`].
/// `Opened` means that a program took it, not only that the request was sent.
pub(crate) fn launch(path: &Path, is_folder: bool) -> Launch {
    let present = if is_folder {
        path.is_dir()
    } else {
        path.is_file()
    };
    if !present {
        return Launch::Missing;
    }
    let sent = if is_folder {
        shell::open_folder(path).map(|()| Opened::Program)
    } else {
        shell::open_file(path)
    };
    match sent {
        Ok(Opened::Program) => Launch::Opened,
        Ok(Opened::Choice) => Launch::Asked,
        Err(err) if is_folder => Launch::Failed(err.to_string()),
        // The file can go while Windows is looking for its program.
        Err(_) if !path.is_file() => Launch::Missing,
        Err(err) => Launch::Failed(shell::reason(&err)),
    }
}

/// The player and scanner can independently learn a file number that the
/// original volume did not provide. Do not discard a number we already knew.
pub(crate) fn playback_matches(
    saved: models::FileFingerprint,
    observed: Option<models::FileFingerprint>,
) -> bool {
    if saved.is_unknown() {
        return saved.object.is_none()
            || observed.is_some_and(|current| current.object == saved.object);
    }
    observed.is_some_and(|current| current == saved || rematch::same_file(saved, current))
}

pub(crate) struct PendingPlay {
    pub(crate) key: String,
    expected: models::FileFingerprint,
    // A reviewed move to another volume may change the file number again.
    // Compare the worker's observation with the first one we learnt.
    learned: Option<models::FileFingerprint>,
}

impl PendingPlay {
    fn follow(&mut self, next: models::FileFingerprint) {
        if self.expected.object.is_none() && next.object.is_some() {
            self.learned = Some(next);
        }
        self.expected = next;
    }
}

/// A manual choice supersedes every earlier launch for that video. Concurrent
/// launches have independent IDs so one failure cannot hide another success.
#[derive(Default)]
pub(crate) struct PendingPlays {
    next: u64,
    pub(crate) active: HashMap<u64, PendingPlay>,
}

impl PendingPlays {
    pub(crate) fn start(&mut self, key: &str, fingerprint: models::FileFingerprint) -> u64 {
        self.next += 1;
        self.active.insert(
            self.next,
            PendingPlay {
                key: key.to_owned(),
                expected: fingerprint,
                learned: None,
            },
        );
        self.next
    }

    pub(crate) fn override_watch(&mut self, key: &str) {
        self.active.retain(|_, play| play.key != key);
    }

    // A scan can finish between handing a file to the player and receiving
    // its reply. Apply only moves committed to the catalogue, once per scan.
    // Following a chain transitively would assign a play to another video.
    pub(crate) fn relocate(&mut self, moved: &BTreeMap<String, merge::Relocation>) {
        self.active.retain(|_, play| {
            if let Some(destination) = moved.get(&play.key) {
                if play.expected != destination.before {
                    return false;
                }
                play.key.clone_from(&destination.key);
                play.follow(destination.after);
            }
            true
        });
    }

    // Once a scan removes or replaces a record, even putting the original
    // back at that path must not revive the outstanding play.
    pub(crate) fn reconcile(&mut self, current: impl Fn(&str) -> Option<models::FileFingerprint>) {
        self.active.retain(|_, play| {
            let Some(now) = current(&play.key) else {
                return false;
            };
            // A zero-byte placeholder dated at the epoch has only a file
            // number. If it filled in place, the player must confirm the
            // exact size and time the scan learned for that same number.
            if play.expected.is_unknown()
                && play.expected.object.is_some()
                && play.expected.object == now.object
                && now.modified_unix_secs != 0
            {
                play.learned = Some(now);
            } else if now != play.expected && !rematch::same_file(play.expected, now) {
                return false;
            }
            play.follow(now);
            true
        });
    }

    pub(crate) fn finish(&mut self, id: u64) -> Option<(String, models::FileFingerprint)> {
        self.finish_checked(id, None)
    }

    pub(crate) fn finish_checked(
        &mut self,
        id: u64,
        observed: Option<models::FileFingerprint>,
    ) -> Option<(String, models::FileFingerprint)> {
        let play = self.active.remove(&id)?;
        if play.learned.is_some() && play.learned != observed {
            return None;
        }
        Some((play.key, play.expected))
    }
}

/// Use the actual catalogue path for a specific video. Season numbers
/// determine playback order, but never supply any part of a folder name.
pub(crate) fn video_parent(
    catalog: &AxonDirectoryCatalog,
    folder: &Path,
    key: &str,
) -> Option<PathBuf> {
    if !catalog.entries.contains_key(key) || !models::valid_library_key(key) {
        return None;
    }
    library_path(folder, key).parent().map(Path::to_path_buf)
}

/// A restored file can have the exact same key and fingerprint. Drop the
/// old launches and pick as soon as the catalogue removes the video.
pub(crate) fn forget_recycled_video(
    key: &str,
    plays: &mut PendingPlays,
    last_pick: &mut Option<shelf::NextUp>,
) {
    plays.override_watch(key);
    if last_pick.as_ref().map(shelf::NextUp::video_key) == Some(key) {
        *last_pick = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        scanner::{self, ScanRequest},
        unix_now,
    };
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::{Duration, UNIX_EPOCH},
    };

    #[test]
    fn playback_accepts_a_new_file_number_without_ignoring_an_existing_one() {
        let saved = models::FileFingerprint {
            size_bytes: 40,
            modified_unix_secs: 320,
            modified_subsec_nanos: 123,
            object: None,
        };
        let known = saved.with_object(Some([11, 12]));
        let replacement = saved.with_object(Some([11, 13]));
        assert!(playback_matches(saved, Some(known)));
        assert!(playback_matches(saved, Some(saved)));
        assert!(playback_matches(known, Some(known)));
        assert!(!playback_matches(known, Some(replacement)));
        assert!(!playback_matches(known, Some(saved)));
        assert!(!playback_matches(saved, None));
        assert!(!playback_matches(
            saved,
            Some(models::FileFingerprint {
                modified_subsec_nanos: 124,
                ..known
            })
        ));
        let id_only = models::FileFingerprint::default().with_object(known.object);
        assert!(playback_matches(id_only, Some(known)));
        assert!(!playback_matches(id_only, Some(replacement)));
        assert!(!playback_matches(id_only, None));
    }

    #[test]
    fn a_play_started_with_only_a_file_number_must_confirm_the_new_stamp() {
        let mut plays = PendingPlays::default();
        let saved =
            models::FileFingerprint::from_metadata(0, UNIX_EPOCH).with_object(Some([1, 10]));
        let full = models::FileFingerprint::from_metadata(25, UNIX_EPOCH + Duration::from_secs(45))
            .with_object(saved.object);
        assert!(playback_matches(saved, Some(full)));
        let opened = plays.start("a.mkv", saved);
        let stale = plays.start("a.mkv", saved);
        let missing = plays.start("a.mkv", saved);
        let replaced = plays.start("b.mkv", saved);
        let unknown = plays.start("c.mkv", models::FileFingerprint::default());
        plays.reconcile(|key| match key {
            "b.mkv" => Some(full.with_object(Some([1, 11]))),
            _ => Some(full),
        });
        assert_eq!(plays.active.len(), 3);
        assert_eq!(
            plays.finish_checked(opened, Some(full)),
            Some(("a.mkv".into(), full))
        );
        let changed = models::FileFingerprint {
            size_bytes: 26,
            ..full
        };
        assert_eq!(plays.finish_checked(stale, Some(changed)), None);
        assert_eq!(plays.finish_checked(missing, None), None);
        assert_eq!(plays.finish_checked(replaced, Some(full)), None);
        assert_eq!(plays.finish_checked(unknown, Some(full)), None);
    }

    #[test]
    fn a_player_reply_must_match_the_id_learnt_during_a_rescan_even_after_a_move() {
        let mut plays = PendingPlays::default();
        let stamp = models::FileFingerprint {
            size_bytes: 25,
            modified_unix_secs: 45,
            ..Default::default()
        };
        let known = stamp.with_object(Some([1, 10]));
        let replacement = stamp.with_object(Some([1, 11]));
        let moved = stamp.with_object(Some([2, 1]));
        let first = plays.start("a.mkv", stamp);
        let stale = plays.start("a.mkv", stamp);
        let unverified = plays.start("a.mkv", stamp);
        let slow = plays.start("a.mkv", stamp);
        plays.reconcile(|_| Some(known));
        assert_eq!(
            plays.finish_checked(first, Some(known)),
            Some(("a.mkv".into(), known))
        );
        assert_eq!(plays.finish_checked(stale, Some(replacement)), None);
        assert_eq!(plays.finish_checked(unverified, Some(stamp)), None);
        plays.relocate(&BTreeMap::from([(
            "a.mkv".into(),
            merge::Relocation {
                key: "b.mkv".into(),
                before: known,
                after: moved,
            },
        )]));
        plays.reconcile(|key| (key == "b.mkv").then_some(moved));
        assert_eq!(
            plays.finish_checked(slow, Some(known)),
            Some(("b.mkv".into(), moved))
        );
        assert!(plays.active.is_empty());
    }

    #[test]
    fn bringing_back_a_removed_or_replaced_file_does_not_revive_a_pending_play() {
        let mut plays = PendingPlays::default();
        let before = models::FileFingerprint {
            size_bytes: 25,
            modified_unix_secs: 45,
            object: Some([1, 10]),
            ..Default::default()
        };
        let removed = plays.start("one.mkv", before);
        let replaced = plays.start("two.mkv", before);
        let steady = plays.start("three.mkv", before);
        plays.reconcile(|key| match key {
            "one.mkv" => None,
            "two.mkv" => Some(before.with_object(Some([1, 11]))),
            _ => Some(before),
        });
        plays.reconcile(|_| Some(before));
        assert!(plays.finish_checked(removed, Some(before)).is_none());
        assert!(plays.finish_checked(replaced, Some(before)).is_none());
        assert_eq!(
            plays.finish_checked(steady, Some(before)),
            Some(("three.mkv".into(), before))
        );
    }

    #[test]
    fn manual_watch_choice_supersedes_only_earlier_plays_of_that_video() {
        let mut plays = PendingPlays::default();
        let first = plays.start("one.mkv", Default::default());
        let second = plays.start("one.mkv", Default::default());
        let other = plays.start("two.mkv", Default::default());
        plays.override_watch("one.mkv");
        let later = plays.start("one.mkv", Default::default());
        assert!(plays.finish(second).is_none());
        assert!(plays.finish(other).is_some());
        assert!(plays.finish(first).is_none());
        assert!(plays.finish(later).is_some());
        assert!(plays.active.is_empty());
    }

    #[test]
    fn failed_launch_does_not_cancel_overlapping_success() {
        let mut plays = PendingPlays::default();
        let slow = plays.start("video.mkv", Default::default());
        let failed = plays.start("video.mkv", Default::default());
        assert!(plays.finish(failed).is_some());
        assert!(plays.finish(slow).is_some());
        let old = plays.start("video.mkv", Default::default());
        plays.active.clear();
        let reopened = plays.start("video.mkv", Default::default());
        assert!(plays.finish(old).is_none());
        assert!(plays.finish(reopened).is_some());
    }

    #[test]
    fn player_replies_follow_each_committed_move_once_and_respect_newer_manual_marks() {
        let mut plays = PendingPlays::default();
        let to = |name: &str| merge::Relocation {
            key: name.to_owned(),
            before: Default::default(),
            after: Default::default(),
        };
        let a = plays.start("a.mkv", Default::default());
        let b = plays.start("b.mkv", Default::default());
        let c = plays.start("c.mkv", Default::default());
        let also_a = plays.start("a.mkv", Default::default());
        plays.relocate(&BTreeMap::from([
            ("a.mkv".into(), to("b.mkv")),
            ("b.mkv".into(), to("c.mkv")),
            ("c.mkv".into(), to("a.mkv")),
        ]));
        assert_eq!(plays.finish(a).map(|p| p.0).as_deref(), Some("b.mkv"));
        plays.override_watch("c.mkv");
        plays.relocate(&BTreeMap::from([("b.mkv".into(), to("new/name.mkv"))]));
        assert_eq!(
            plays.finish(also_a).map(|p| p.0).as_deref(),
            Some("new/name.mkv")
        );
        assert!(plays.finish(b).is_none());
        assert_eq!(plays.finish(c).map(|p| p.0).as_deref(), Some("a.mkv"));
        assert!(plays.active.is_empty());
    }

    #[test]
    fn a_verified_volume_change_updates_the_play_but_a_replacement_cannot_inherit_it() {
        let mut plays = PendingPlays::default();
        let before = models::FileFingerprint {
            size_bytes: 22,
            modified_unix_secs: 120,
            object: Some([1, 10]),
            ..Default::default()
        };
        let after = before.with_object(Some([2, 20]));
        let replacement = before.with_object(Some([1, 11]));
        assert!(before.can_move_to(after));
        let original = plays.start("old.mkv", before);
        let stale = plays.start("old.mkv", replacement);
        plays.relocate(&BTreeMap::from([(
            "old.mkv".into(),
            merge::Relocation {
                key: "drive/new.mkv".into(),
                before,
                after,
            },
        )]));
        assert_eq!(
            plays.finish(original),
            Some(("drive/new.mkv".into(), after))
        );
        assert_eq!(plays.finish(stale), None);
    }

    #[test]
    fn a_pending_play_tracks_a_renamed_file_through_a_scan_and_catalogue_reopen() {
        let root =
            std::env::temp_dir().join(format!("kinochest-rename-play-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let original = "Old title.mkv";
        let renamed = "New title.mkv";
        let scan = |catalog: &AxonDirectoryCatalog| {
            scanner::scan_directory(
                ScanRequest {
                    folder: root.clone(),
                    snapshot: scanner::snapshot_of(catalog),
                    api_key: String::new(),
                    omdb_key_added_unix_secs: 0,
                    tvdb: Default::default(),
                    tvdb_key_added_unix_secs: 0,
                    tmdb: Default::default(),
                    tmdb_token_added_unix_secs: 0,
                    ignore_samples: true,
                    cancel: Arc::new(AtomicBool::new(false)),
                    now: unix_now(),
                },
                |_| {},
            )
        };
        std::fs::write(root.join(original), b"movie file").unwrap();
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let first = scan(&catalog);
        merge::apply_scan_result(&mut catalog, &first);
        let fingerprint = *catalog.entries[original].fingerprint();
        let mut plays = PendingPlays::default();
        let launch = plays.start(original, fingerprint);
        std::fs::rename(root.join(original), root.join(renamed)).unwrap();
        let change = scan(&catalog);
        assert!(scanner::review_still_valid(
            &change,
            &[original.to_owned()],
            &AtomicBool::new(false)
        ));
        let applied = merge::apply_scan_result(&mut catalog, &change);
        plays.relocate(&applied.relocated);
        let (key, expected) = plays.finish(launch).unwrap();
        assert_eq!(expected, fingerprint);
        assert_eq!(key, renamed);
        assert_eq!(*catalog.entries[&key].fingerprint(), fingerprint);
        catalog.entries.get_mut(&key).unwrap().set_watched(true);
        let catalogue_folder = root.join(CATALOGUE_FOLDER);
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        let reopened = Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog;
        assert!(reopened.entries[renamed].is_watched());
        assert!(!reopened.entries.contains_key(original));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restoring_a_recycled_video_cannot_revive_its_pending_plays() {
        let mut plays = PendingPlays::default();
        let stamp = models::FileFingerprint {
            size_bytes: 25,
            modified_unix_secs: 45,
            object: Some([1, 10]),
            ..Default::default()
        };
        let sibling = stamp.with_object(Some([1, 11]));
        let first = plays.start("one.mkv", stamp);
        let second = plays.start("one.mkv", stamp);
        let kept = plays.start("two.mkv", sibling);
        let pick = shelf::NextUp::Movie("two.mkv".into());
        let mut last_pick = Some(pick.clone());
        forget_recycled_video("one.mkv", &mut plays, &mut last_pick);
        assert_eq!(last_pick, Some(pick));
        plays.reconcile(|key| match key {
            "one.mkv" => Some(stamp),
            "two.mkv" => Some(sibling),
            _ => None,
        });
        assert_eq!(plays.finish_checked(first, Some(stamp)), None);
        assert_eq!(plays.finish_checked(second, Some(stamp)), None);
        assert_eq!(
            plays.finish_checked(kept, Some(sibling)),
            Some(("two.mkv".into(), sibling))
        );
    }

    #[test]
    fn surprise_me_can_pick_a_new_video_at_a_recycled_path() {
        for pick in [
            shelf::NextUp::Movie("film.mkv".into()),
            shelf::NextUp::Episode {
                series: "show".into(),
                episode: "pilot.mkv".into(),
            },
        ] {
            let mut last_pick = Some(pick.clone());
            let mut plays = PendingPlays::default();
            forget_recycled_video(pick.video_key(), &mut plays, &mut last_pick);
            assert!(last_pick.is_none());
            let choices = [pick, shelf::NextUp::Movie("other.mkv".into())];
            assert_eq!(
                shelf::surprise_pick(&choices, 0, last_pick.as_ref()),
                Some(&choices[0])
            );
        }
    }
}
