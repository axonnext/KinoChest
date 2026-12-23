//! The menu bar as Windows shows it. The window describes the entries and runs their commands (see
//! `menu_bar.slint`); this hands them to Slint, which gives them to Windows.

use super::bindings::{MainWindow, MenuCommand, MenuLine};
use slint::private_unstable_api::re_exports::{
    Menu, MenuEntry, MenuVTable, MenuVTable_static, VRc, WindowInner, vtable,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, SharedVector, Weak};

/// Keeps the menu bar in the window. Slint itself holds no more than a weak reference to it.
pub(crate) struct NativeMenuBar {
    _menu: VRc<MenuVTable>,
}

/// Gives the menu bar to Windows. Anywhere else the window draws its own.
pub(crate) fn show_native_menu_bar(ui: &MainWindow) -> Option<NativeMenuBar> {
    let window = WindowInner::from_pub(ui.window());
    if !cfg!(windows) || !window.supports_native_menu_bar() {
        return None;
    }
    let menu = VRc::into_dyn(VRc::new(MenuBar { ui: ui.as_weak() }));
    ui.set_native_menu_bar(true);
    window.setup_menubar(menu.clone());
    Some(NativeMenuBar { _menu: menu })
}

const LIBRARY: &str = "library";
const HELP: &str = "help";

struct MenuBar {
    ui: Weak<MainWindow>,
}

impl MenuBar {
    /// The entries under `parent`, or those of the bar itself.
    fn entries(ui: &MainWindow, parent: Option<&str>) -> Vec<MenuEntry> {
        match parent {
            None => vec![
                menu(LIBRARY, "Library"),
                command(&ui.get_settings_entry()),
                menu(HELP, "Help"),
            ],
            Some(LIBRARY) => groups(&ui.get_library_menu()),
            Some(HELP) => groups(&ui.get_help_menu()),
            Some(_) => Vec::new(),
        }
    }

    /// The command of an entry, if it can still run: something else may have begun while the menu
    /// was open.
    fn chosen(ui: &MainWindow, id: &str) -> Option<MenuCommand> {
        let menus = [ui.get_library_menu(), ui.get_help_menu()];
        menus
            .iter()
            .flat_map(|menu| menu.iter())
            .flat_map(|group| group.iter().collect::<Vec<_>>())
            .chain([ui.get_settings_entry()])
            .find(|line| line.enabled && line_id(line) == id)
            .map(|line| line.command)
    }
}

impl Menu for MenuBar {
    fn sub_menu(&self, parent: Option<&MenuEntry>, entries: &mut SharedVector<MenuEntry>) {
        *entries = self.ui.upgrade().map_or_else(SharedVector::default, |ui| {
            Self::entries(&ui, parent.map(|entry| entry.id.as_str()))
                .into_iter()
                .collect()
        });
    }

    fn activate(&self, entry: &MenuEntry) {
        if let Some(ui) = self.ui.upgrade()
            && let Some(command) = Self::chosen(&ui, &entry.id)
        {
            ui.invoke_run_command(command);
        }
    }

    fn visible(&self) -> bool {
        true
    }
}

MenuVTable_static!(static MENU_BAR_VT for MenuBar);

fn line_id(line: &MenuLine) -> SharedString {
    slint::format!("{:?}", line.command)
}

fn menu(id: &str, title: &str) -> MenuEntry {
    MenuEntry {
        title: title.into(),
        id: id.into(),
        enabled: true,
        has_sub_menu: true,
        ..MenuEntry::default()
    }
}

fn command(line: &MenuLine) -> MenuEntry {
    MenuEntry {
        title: line.title.clone(),
        id: line_id(line),
        enabled: line.enabled,
        ..MenuEntry::default()
    }
}

/// The lines of a menu, with a separator between its groups.
fn groups(groups: &ModelRc<ModelRc<MenuLine>>) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    for group in groups.iter() {
        if !entries.is_empty() {
            entries.push(MenuEntry {
                is_separator: true,
                ..MenuEntry::default()
            });
        }
        entries.extend(group.iter().map(|line| command(&line)));
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MainWindow::bindings::{AboutData, ImdbData, LibraryData, ScanData, SettingsData};
    use crate::MainWindow::offscreen::offscreen_window;
    use std::{cell::RefCell, rc::Rc};

    fn entries(bar: &MenuBar, parent: Option<&MenuEntry>) -> Vec<MenuEntry> {
        let mut entries = SharedVector::default();
        bar.sub_menu(parent, &mut entries);
        entries.iter().cloned().collect()
    }

    fn titles(entries: &[MenuEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.title.as_str()).collect()
    }

    #[test]
    fn the_bar_has_two_menus_and_settings_between_them() {
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let bar = MenuBar { ui: ui.as_weak() };
        let top = entries(&bar, None);
        assert_eq!(titles(&top), ["Library", "Settings", "Help"]);
        let menus: Vec<_> = top.iter().map(|entry| entry.has_sub_menu).collect();
        assert_eq!(menus, [true, false, true]);
        assert!(entries(&bar, Some(&top[1])).is_empty());
        let library = entries(&bar, Some(&top[0]));
        assert_eq!(
            titles(&library),
            [
                "Add Library…",
                "Rescan",
                "",
                "Find Matches and Ratings…",
                "Find Unmatched…",
                "Fix Unsorted…",
                "Find Missing Episode Ratings…",
                "",
                "Export Catalogue…",
                "Import Catalogue…",
            ]
        );
        for entry in &library {
            assert_eq!(entry.is_separator, entry.title.is_empty());
            assert!(!entry.has_sub_menu);
            // Without a library there is nothing to do but add one.
            assert_eq!(entry.enabled, entry.title == "Add Library…");
        }
        let help = entries(&bar, Some(&top[2]));
        assert_eq!(titles(&help), ["KinoChest Help", "About KinoChest"]);
        // Only Windows shows it. Everywhere else, and in the tests, the window draws its own.
        assert!(show_native_menu_bar(&ui).is_none() && !ui.get_native_menu_bar());
    }

    #[test]
    fn an_entry_runs_its_command_once_and_only_while_it_is_enabled() {
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let bar = MenuBar { ui: ui.as_weak() };
        let log = Rc::new(RefCell::new(Vec::new()));
        let library = ui.global::<LibraryData>();
        let scan = ui.global::<ScanData>();
        let imdb = ui.global::<ImdbData>();
        macro_rules! note {
            ($($data:ident.$callback:ident, $name:literal;)*) => {$({
                let log = log.clone();
                $data.$callback(move || log.borrow_mut().push($name));
            })*};
        }
        note! {
            library.on_add, "add";
            scan.on_rescan, "rescan";
            imdb.on_find_matches_and_ratings, "both";
            imdb.on_find_matches, "matches";
            imdb.on_fix_unsorted, "unsorted";
            imdb.on_find_missing_ratings, "episodes";
            library.on_export_catalogue, "export";
            library.on_import_catalogue, "import";
            imdb.on_cancel, "cancel";
            ui.on_open_help, "help";
        }
        library.set_opened(true);
        let top = entries(&bar, None);
        let lines = entries(&bar, Some(&top[0]));
        for line in &lines {
            bar.activate(line);
        }
        let help = entries(&bar, Some(&top[2]));
        bar.activate(&help[0]);
        assert_eq!(
            log.take(),
            [
                "add", "rescan", "both", "matches", "unsorted", "episodes", "export", "import",
                "help"
            ]
        );
        // The menu was open when a scan and a search began.
        scan.set_running(true);
        bar.activate(&lines[0]);
        bar.activate(&lines[1]);
        assert!(log.borrow().is_empty());
        imdb.set_combined_active(true);
        assert_eq!(
            entries(&bar, Some(&top[0]))[3].title.as_str(),
            "Cancel IMDb Search"
        );
        bar.activate(&lines[3]);
        assert_eq!(log.take(), ["cancel"]);

        let settings = ui.global::<SettingsData>();
        bar.activate(&top[1]);
        assert!(settings.get_shown());
        assert_eq!(settings.get_session(), 1);
        assert!(!entries(&bar, None)[1].enabled);
        bar.activate(&top[1]);
        assert_eq!(settings.get_session(), 1);
        // About opens over Settings, and once.
        bar.activate(&help[1]);
        assert!(ui.global::<AboutData>().get_shown());
        assert!(entries(&bar, Some(&top[2])).iter().all(|e| !e.enabled));
        // The menus and the library stay out of reach behind them.
        scan.set_running(false);
        for line in &lines {
            bar.activate(line);
        }
        assert!(log.borrow().is_empty());
        drop(ui);
        assert!(entries(&bar, None).is_empty());
        bar.activate(&top[1]);
    }
}
