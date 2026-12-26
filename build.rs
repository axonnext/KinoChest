// SPDX-License-Identifier: GPL-3.0-only
const MAIN_WINDOW: &str = "src/KinoChest/MainWindow/MainWindow.slint";

fn main() {
    embed_help().expect("Could not bundle KinoChest Help");
    stage_title_data().expect("Could not stage the title reference data");
    slint_build::compile(MAIN_WINDOW)
        .unwrap_or_else(|error| panic!("Failed to compile the Slint UI ({MAIN_WINDOW}): {error}"));

    // The program's icon and manifest (assets/kinochest.rc), built into kinochest.exe: the Windows
    // SDK's rc.exe compiles them for MSVC builds, and MinGW's windres for GNU ones. Both look for
    // the files in assets.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/kinochest.rc");
        println!("cargo:rerun-if-changed=assets/kinochest.ico");
        println!("cargo:rerun-if-changed=assets/kinochest.manifest");
        embed_resource::compile(
            "assets/kinochest.rc",
            embed_resource::ParamsIncludeDirs(["assets"]),
        )
        .manifest_required()
        .expect("Failed to build the program's icon and manifest (assets/kinochest.rc) into kinochest.exe");
    }
}

// Keep reference data separate from the executable. Stage it for cargo run
// and for the platform-specific release directory used by cross builds.
fn stage_title_data() -> std::io::Result<()> {
    use std::{fs, io, path::PathBuf};
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo build directory"));
    let profile = out
        .ancestors()
        .find(|p| p.file_name().is_some_and(|s| s == "build"))
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            io::Error::other("Cannot locate the Cargo output directory for title data")
        })?;
    let dest = profile.join("resources");
    fs::create_dir_all(&dest)?;
    for file in ["region-codes.axn2", "LICENSE-UNICODE.txt"] {
        let src = PathBuf::from("resources").join(file);
        println!("cargo:rerun-if-changed={}", src.display());
        let bytes = fs::read(&src)?;
        let target = dest.join(file);
        // A deleted or replaced staged copy should be repaired on the next build.
        println!("cargo:rerun-if-changed={}", target.display());
        if fs::read(&target).ok().as_ref() != Some(&bytes) {
            fs::write(target, &bytes)?;
        }
    }
    Ok(())
}

// Derive the embedded guide and the updater's file list from the same directory.
fn embed_help() -> std::io::Result<()> {
    use std::{fs, io, path::PathBuf};
    println!("cargo:rerun-if-changed=KCW_Help.html");
    println!("cargo:rerun-if-changed=Help");
    let mut files = Vec::new();
    for entry in fs::read_dir("Help")? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("Invalid Help filename"))?;
        let valid = name.split_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty()
                && stem
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                && matches!(ext, "html" | "css" | "js" | "png")
        });
        if !valid || !entry.file_type()?.is_file() {
            return Err(io::Error::other(format!(
                "Unexpected entry in Help: {name}"
            )));
        }
        files.push(name);
    }
    if !files.iter().any(|name| name.ends_with(".html")) {
        return Err(io::Error::other("No Help topics found"));
    }
    files.sort_unstable();
    let mut manifest = String::from("&[\n");
    for name in files {
        manifest.push_str(&format!(
            "(\"Help/{name}\", include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/Help/{name}\")) as &[u8]),\n"
        ));
    }
    manifest.push(']');
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo build directory"));
    fs::write(out.join("help_files.rs"), manifest)
}
