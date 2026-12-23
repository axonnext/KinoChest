// SPDX-License-Identifier: GPL-3.0-only
// Release builds are GUI-subsystem executables on Windows, so launching the app from Explorer or
// the Start menu does not open a console window next to it. Debug builds keep the console for
// diagnostics. Ignored on other platforms.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The four source directories are also the four top-level Rust modules.
#[allow(non_snake_case)]
mod Controls;
#[allow(non_snake_case)]
mod Core;
#[allow(non_snake_case)]
mod MainWindow;
#[allow(non_snake_case)]
mod ViewModels;

use Core::{
    axon_store,
    catalogue::{CATALOGUE_FOLDER, Catalogue},
    update,
};
use MainWindow::prompts;
use std::sync::Arc;

fn main() -> Result<(), slint::PlatformError> {
    let folders = match axon_store::app_folders() {
        Ok(dir) => dir,
        Err(error) => {
            prompts::error(format!(
                "Could not open KinoChest’s folders. Settings and catalogue files were left untouched. {error}"
            ));
            return Ok(());
        }
    };
    let app_dir = &folders.program;
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--update")
    {
        if folders.installed() {
            prompts::notice("Close KinoChest and run the Windows installer to update this copy.");
            return Ok(());
        }
        prompts::update_copy(app_dir);
        return Ok(());
    }
    // Hold the library writer lock until shutdown.
    let _writer_lock = match folders.lock_library() {
        Ok(file) => file,
        Err(error) => {
            prompts::error(format!(
                "Could not lock the catalogue. {error} Close KinoChest in other sessions and check access to the data folder."
            ));
            return Ok(());
        }
    };
    let prepared = if folders.installed() {
        update::prepare_installed_library(app_dir, prompts::first_launch)
    } else {
        update::prepare(app_dir).map(Some)
    };
    let data = match prepared {
        Ok(Some(data)) => data,
        Ok(None) => return Ok(()),
        Err(error) => {
            prompts::error(format!("Could not prepare the data folder. {error}"));
            return Ok(());
        }
    };
    let catalog_path = data.join(CATALOGUE_FOLDER);
    let catalogue = match Catalogue::open(&catalog_path) {
        Ok(opened) => Arc::new(opened),
        Err(error) => {
            prompts::error(error);
            return Ok(());
        }
    };
    ViewModels::run(app_dir, catalog_path, catalogue)
}
