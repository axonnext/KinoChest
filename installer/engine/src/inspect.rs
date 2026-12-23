//! Read-only checks for Setup. Repeat checks under the transaction's locks
//! immediately before changing any program files.
use super::*;

pub(super) struct Layout {
    pub had_data: bool,
    pub had_resources: bool,
    pub had_help: bool,
    pub has_marker: bool,
    pub fresh_install: bool,
}

pub(super) fn layout(root: &Path, action: Action) -> Result<Layout> {
    // The installer checks the version before requesting an update.
    // Also enforce its fixed destination in the elevated Windows helper.
    #[cfg(all(windows, not(test)))]
    if action == Action::Update {
        provision::check_update_root(root)?;
    }
    check_destination(root)?;
    let present = check(root, true)?;
    let marker = root.join(MARK);
    let mut layout = Layout {
        had_data: check(&root.join("data"), true)?,
        had_resources: check(&root.join("resources"), true)?,
        had_help: check(&root.join("Help"), true)?,
        has_marker: check_program_file(&marker).map_err(marker_error)?,
        fresh_install: false,
    };
    let owned = action == Action::Repair
        || (layout.has_marker && valid_marker(&marker).map_err(marker_error)?);
    if action == Action::Update && !owned {
        // Without a marker, require an executable. Personal files
        // alone are never proof of an installed program.
        let exe = root.join("kinochest.exe");
        if !check_program_file(&exe)? || fs::metadata(&exe)?.len() == 0 {
            return Err(Error::other(
                "No existing KinoChest program to update. Reopen Setup to check the installation.",
            ));
        }
    }
    if !owned && (layout.has_marker || check_program_file(&root.join(UN))?) {
        return Err(Error::other(
            "This folder has no matching KinoChest installation record.",
        ));
    }
    // A restored library can have no program marker, yet still
    // contain an owner's settings and library. Only an empty destination
    // or the recognised remains of a first attempt may take a new source.
    if !owned
        && !check_program_file(&root.join("kinochest.exe"))?
        && !check(&root.join("settings.axn2"), false)?
        && !check(&root.join("data/catalogue"), true)?
        && !check(&root.join("kinochest.lock"), false)?
        // A restored library can hold keys, an export, a pending settings
        // save or a journal even when there is no catalogue or settings file.
        // A recognised file and valid owner keep this a reinstall.
        && !(layout.had_data && retained_library(root)?)
    {
        if present && !empty_or_unfinished_install(root)? {
            return Err(Error::other(
                "Select an empty folder or the folder containing kinochest.exe.",
            ));
        }
        layout.fresh_install = action == Action::Install;
    }
    for (top, stored) in [
        ("keys.axn2", "data/keys.axn2"),
        ("media_catalog.axn2", "data/media_catalog.axn2"),
    ] {
        let at_root = check(&root.join(top), false)?;
        if check(&root.join(stored), false)? && at_root {
            return Err(Error::other(format!(
                "Both {top} and {stored} exist. Check both copies before continuing."
            )));
        }
    }
    Ok(layout)
}

// Probe the ability to rename the marker without actually changing it.
// A running copy of KinoChest deliberately denies FILE_SHARE_DELETE.
#[cfg(windows)]
fn check_marker_available(path: &Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let handle = fs::OpenOptions::new()
        .access_mode(0x0001_0000) // DELETE
        .share_mode(7)
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)
        .map_err(marker_error)?;
    check_open_object(&handle, path, false)
}

pub(super) fn preflight(
    root: &Path,
    action: Action,
    files: &[(&str, &str)],
) -> Result<&'static str> {
    let state = layout(root, action)?;
    let _locks = [
        hold_writer_lock(&root.join("kinochest.lock"))?,
        hold_writer_lock(&root.join("data/kinochest.lock"))?,
    ];
    #[cfg(windows)]
    if state.has_marker {
        check_marker_available(&root.join(MARK))?;
    }
    for name in files.iter().map(|f| f.0).chain([HINT]) {
        check_program_file(&root.join(name))?;
    }
    check_library(root)?;
    if action == Action::Update {
        return Ok(if needs_repair(root) {
            "Ready to update the program only. Run Setup again after updating and choose Repair to restore missing library locations."
        } else {
            "Ready to update. No active library locks. Settings and data stay in place."
        });
    }
    Ok(if state.has_marker || action == Action::Repair {
        "Ready. Installation folder checked. No active library locks."
    } else {
        "Ready. Destination checked. No active library locks."
    })
}

#[cfg(not(test))]
pub(super) const REPAIR_GUIDANCE: &str =
    "Run Setup again and choose Repair to restore missing library locations.";

pub(super) fn needs_repair(root: &Path) -> bool {
    !root.join("data").is_dir() || !root.join("settings.axn2").is_file()
}

pub(super) fn check_library(root: &Path) -> Result<()> {
    #[cfg(all(windows, not(test)))]
    provision::preflight(root)?;
    #[cfg(any(not(windows), test))]
    {
        check_program_file(&root.join("settings.axn2"))?;
        let owner = root.join("KinoChest.owner");
        if check_program_file(&owner)? {
            if fs::metadata(&owner)?.len() > 192 {
                return Err(Error::other("Invalid KinoChest.owner."));
            }
            validate_owner_sid(&fs::read_to_string(owner)?)?;
        }
    }
    Ok(())
}

pub(super) fn message(text: &str, limit: usize) -> String {
    // Bound UTF-8 bytes as well as the UTF-16 character count used by NSIS.
    let mut short = String::new();
    for c in text.chars() {
        if short.len() + c.len_utf8() > limit {
            break;
        }
        short.push(if c.is_control() { ' ' } else { c });
    }
    short
}

fn installed_match(path: &Path, expected: &str) -> Result<Option<bool>> {
    if check_program_file(path)? {
        matches_hash(path, expected).map(Some)
    } else {
        Ok(None)
    }
}

pub(super) fn summary(root: &Path, files: &[(&str, &str)]) -> Result<(bool, String)> {
    check_destination(root)?;
    // Never look below an unsafe directory, even in an otherwise healthy tree.
    for dir in ["Help", "resources"] {
        check(&root.join(dir), true)?;
    }
    let mut issues = Vec::new();
    let record = root.join(MARK);
    if !check_program_file(&record)
        .and_then(|present| Ok(present && valid_marker(&record)?))
        .unwrap_or(false)
    {
        issues.push(format!("Missing or damaged {MARK}"));
    }
    let (mut good, mut missing, mut changed, mut blocked) = (0, 0, 0, 0);
    for &(name, expected) in files {
        match installed_match(&root.join(name), expected) {
            Ok(Some(true)) => good += 1,
            Ok(None) => {
                missing += 1;
                issues.push(format!("Missing {name}"));
            }
            Ok(Some(false)) => {
                changed += 1;
                issues.push(format!("Changed {name}"));
            }
            Err(_) => {
                blocked += 1;
                issues.push(format!("Unreadable {name}"));
            }
        }
    }
    let mut status = format!(
        "{good}/{} SHA-256 matches. {missing} missing, {changed} changed, {blocked} unreadable.",
        files.len()
    );
    if issues.is_empty() {
        status.push_str(" Installation record verified.");
    }
    for (i, issue) in issues.iter().enumerate() {
        if status.len() + issue.len() > 860 {
            write!(status, " Plus {} more.", issues.len() - i).unwrap();
            break;
        }
        write!(status, " {issue}.").unwrap();
    }
    Ok((issues.is_empty(), message(&status, 900)))
}
