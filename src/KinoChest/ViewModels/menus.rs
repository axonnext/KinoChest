//! Context menus, and the folders and web pages they open.
use super::{
    DetailsData, ItemActions, MainWindow, RematchData, app,
    deletion::ask_delete,
    details::open_details,
    in_background,
    playback::play_video,
    refresh,
    series::open_cover,
    set_status,
    watched::{set_watched_all, toggle_watched},
};
use crate::Core::{
    background::Kind::Interactive,
    media_identity,
    models::{library_path, series_open_link},
    playback::{Launch, launch, video_parent},
    rematch,
    shelf::{self, CoverTarget, cover_target, landing::series_action_target},
    shell,
};
use slint::{ComponentHandle, SharedString};
use std::path::PathBuf;

pub(super) fn register(ui: &MainWindow) {
    {
        let weak = ui.as_weak();
        ui.global::<ItemActions>()
            .on_open_link(move |url: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                open_link(&ui, url.as_str());
            });
    }

    {
        let weak = ui.as_weak();
        ui.global::<DetailsData>()
            .on_reveal(move |record_key: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                reveal_in_folder(&ui, record_key.as_str());
            });
    }

    // A context menu's choice (see `menu_chosen`).
    {
        let weak = ui.as_weak();
        ui.global::<ItemActions>().on_menu_chosen(
            move |key: SharedString, action: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                menu_chosen(&ui, key.as_str(), action.as_str());
            },
        );
    }
}

/// Opens a page (a link's button, or its item in a context menu) in the browser.
pub(super) fn open_link(ui: &MainWindow, url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    let url = url.to_string();
    in_background(ui, Interactive, move || {
        let result = shell::open_page(&url);
        move |ui: &MainWindow| {
            if let Err(err) = result {
                set_status(ui, format!("Could not open the browser: {err}"));
            }
        }
    });
}

fn reveal_in_folder(ui: &MainWindow, record_key: &str) {
    let parent = {
        let rc = app();
        let st = rc.borrow();
        st.catalog_folder
            .as_deref()
            .and_then(|folder| video_parent(&st.catalog, folder, record_key))
    };
    if let Some(parent) = parent {
        open_folder(ui, parent);
    }
}

/// Reveal in Folder in a series' context menu: opens the folder that holds all of its episodes
/// (the library's own, when they are spread across it).
fn reveal_series_folder(ui: &MainWindow, group: &str) {
    let path = {
        let rc = app();
        let st = rc.borrow();
        let Some(folder) = &st.catalog_folder else {
            return;
        };
        let Some(inside) = shelf::series_folder(&st.catalog, group) else {
            return;
        };
        if inside.is_empty() {
            folder.clone()
        } else {
            library_path(folder, &inside)
        }
    };
    open_folder(ui, path);
}

fn open_folder(ui: &MainWindow, path: PathBuf) {
    let (root, identity, generation) = {
        let rc = app();
        let st = rc.borrow();
        let Some(folder) = st.catalog_folder.clone() else {
            return;
        };
        if !path.starts_with(&folder) {
            return;
        }
        (
            folder,
            st.catalog.root_identity.clone(),
            st.catalog_generation,
        )
    };
    in_background(ui, Interactive, move || {
        let launched = match media_identity::reveal_directory(&root, &path, &identity) {
            Ok(target) => launch(&target, true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Launch::Missing,
            Err(err) => Launch::Failed(err.to_string()),
        };
        move |ui: &MainWindow| {
            if app().borrow().catalog_generation != generation {
                return;
            }
            match launched {
                Launch::Opened | Launch::Asked => {}
                Launch::Missing => set_status(ui, format!("Folder not found: {}", path.display())),
                Launch::Failed(err) => {
                    set_status(ui, format!("Could not open {}: {err}", path.display()))
                }
            }
        }
    });
}

/// A choice in a context menu (a right click on a cover, a row in the list, or an episode in the
/// series panel). `key` is a movie's or an episode's record key, or a cover key (a movie's names
/// its record, a series' its series); `action` is one of `ItemMenu`'s, which has the same items
/// for every kind of title. For a video each does what its button does (Play, Info, its link,
/// Reveal in Folder, Mark as Watched or Unwatched, Fix Match). Series actions are handled by
/// [`series_menu_chosen`]. Delete, once Proceed answers its question, moves the video's file (or
/// every episode's, for a series) to the Recycle Bin.
fn menu_chosen(ui: &MainWindow, key: &str, action: &str) {
    if action == "delete" {
        ask_delete(ui, key);
        return;
    }
    // A record key first: a folder in a library could be named like a cover key.
    let is_record = app().borrow().catalog.entries.contains_key(key);
    let record_key = match cover_target(key) {
        _ if is_record => key,
        Some(CoverTarget::Movie(record_key)) => record_key,
        Some(CoverTarget::Series(group)) => {
            series_menu_chosen(ui, key, group, action);
            return;
        }
        None => return,
    };
    let rematch = ui.global::<RematchData>();
    match action {
        "play" => play_video(ui, record_key),
        "info" => open_details(ui, &mut app().borrow_mut(), record_key),
        "link" => {
            // What its info page's button opens: a movie's page, or an episode's own.
            let url = app()
                .borrow()
                .catalog
                .entries
                .get(record_key)
                .map(|record| record.info_link().0);
            if let Some(url) = url {
                open_link(ui, &url);
            }
        }
        "reveal" => reveal_in_folder(ui, record_key),
        "watched" => toggle_watched(ui, record_key),
        "fix" => {
            let found = app()
                .borrow()
                .catalog
                .entries
                .get(record_key)
                .map(|record| {
                    (
                        record.raw_filename().to_string(),
                        record.episode_numbers().is_some(),
                    )
                });
            if let Some((filename, is_episode)) = found {
                let hint = rematch.invoke_hint(is_episode);
                rematch.invoke_open(record_key.into(), filename.into(), hint);
            }
        }
        _ => {}
    }
}

/// Play and Reveal follow the displayed episode. The link, watched status,
/// matching and deletion commands still apply to the whole show.
fn series_menu_chosen(ui: &MainWindow, key: &str, group: &str, action: &str) {
    match action {
        "play" | "reveal" | "play-match" | "reveal-match" => {
            let play = matches!(action, "play" | "play-match");
            let destination = {
                let rc = app();
                let st = rc.borrow();
                let (query, scope) = &st.browse.displayed;
                match series_action_target(&st.catalog, group, scope, query) {
                    Ok(Some(key)) => Some(key.to_owned()),
                    Ok(None) if action.ends_with("-match") => {
                        set_status(
                            ui,
                            "The search results have changed. Choose the episode again.",
                        );
                        return;
                    }
                    Ok(None) if play => shelf::next_episode(&st.catalog, group).cloned(),
                    Ok(None) => None,
                    Err(message) => {
                        set_status(ui, message);
                        return;
                    }
                }
            };
            match (play, destination) {
                (true, Some(key)) => play_video(ui, &key),
                (false, Some(key)) => reveal_in_folder(ui, &key),
                (false, None) => reveal_series_folder(ui, group),
                (true, None) => set_status(ui, "That show is no longer in the catalogue."),
            }
        }
        "info" => open_cover(ui, key),
        "link" => {
            let url = {
                let rc = app();
                let st = rc.borrow();
                let episodes = shelf::series_episodes(&st.catalog, group);
                series_open_link(episodes.into_iter().map(|(_, episode)| episode)).0
            };
            open_link(ui, &url);
        }
        "watched" => {
            let rc = app();
            let mut st = rc.borrow_mut();
            if st.catalog_folder.is_none() {
                return;
            }
            let mut episodes = shelf::series_episodes(&st.catalog, group);
            if episodes.is_empty() {
                set_status(ui, "That show is no longer in the catalogue.");
                refresh(ui, &mut st);
                return;
            }
            let all_watched = shelf::series_mark_targets(&mut episodes);
            let owned: Vec<String> = episodes.into_iter().map(|(key, _)| key.clone()).collect();
            let keys: Vec<&str> = owned.iter().map(String::as_str).collect();
            set_watched_all(ui, &mut st, &keys, !all_watched);
        }
        "fix" => {
            let subject = rematch::show_subject(&app().borrow().catalog, group);
            match subject {
                Some(subject) => ui
                    .global::<RematchData>()
                    .invoke_open_show(key.into(), subject.into()),
                None => set_status(ui, "That show is no longer in the catalogue."),
            }
        }
        _ => {}
    }
}
