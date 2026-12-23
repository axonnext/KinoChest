//! Native prompts used before the main window opens and after it has closed. Core never asks the
//! user anything itself: it is given one of these, or the answer.
use crate::Core::update::{self, Recovery};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::{io, path::Path};

fn message(level: MessageLevel, text: impl Into<String>) {
    MessageDialog::new()
        .set_title("KinoChest")
        .set_description(text)
        .set_level(level)
        .show();
}

pub(crate) fn error(text: impl Into<String>) {
    message(MessageLevel::Error, text);
}

pub(crate) fn warning(text: impl Into<String>) {
    message(MessageLevel::Warning, text);
}

pub(crate) fn notice(text: impl Into<String>) {
    message(MessageLevel::Info, text);
}

/// Updates a portable copy the user points to, from the extracted update this program runs in.
pub(crate) fn update_copy(source: &Path) {
    let Some(target) = FileDialog::new()
        .set_title("Choose your existing KinoChest folder")
        .pick_folder()
    else {
        return;
    };
    if MessageDialog::new()
        .set_title("Update KinoChest")
        .set_description(update::update_question(&target))
        .set_buttons(MessageButtons::YesNo)
        .show()
        != MessageDialogResult::Yes
    {
        return;
    }
    let (title, text) = match update::install(source, &target) {
        Ok(path) => (
            "KinoChest updated",
            format!(
                "Open kinochest.exe in {}. Your previous files are in {}. Keep this backup private because it can contain keys.",
                target.display(),
                path.display()
            ),
        ),
        Err(err) => ("KinoChest update stopped", err.to_string()),
    };
    MessageDialog::new()
        .set_title(title)
        .set_description(text)
        .show();
}

// Only a missing source recorded by Setup should prompt the user.
fn recover_missing(folder: &Path) -> Recovery {
    let answer = MessageDialog::new()
        .set_title("Library Folder Unavailable")
        .set_level(MessageLevel::Warning)
        .set_description(format!(
            "KinoChest cannot open the source folder recorded by Setup.\n\n{}\n\n\
             Would you like to locate it?\n\n\
             Yes — select the folder containing kinochest.exe and the library.\n\
             No — start a new library and leave the source unchanged.\n\
             Cancel — close KinoChest. Reconnect the drive and reopen KinoChest to try again.",
            folder.display()
        ))
        .set_buttons(MessageButtons::YesNoCancel)
        .show();
    match answer {
        MessageDialogResult::Yes => FileDialog::new()
            .set_title("Choose the KinoChest Source Folder")
            .pick_folder()
            .map_or(Recovery::Cancel, Recovery::Locate),
        MessageDialogResult::No => Recovery::StartNew,
        _ => Recovery::Cancel,
    }
}

/// Returning false cancels startup before it creates default settings or the
/// catalogue folder, so a temporarily disconnected source can be retried next time.
pub(crate) fn first_launch(root: &Path) -> io::Result<bool> {
    update::launch_with(root, recover_missing)
}
