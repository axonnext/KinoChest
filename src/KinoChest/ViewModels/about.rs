//! Help and About KinoChest. Both open files of the built-in guide in the browser.
use super::{AboutData, MainWindow, in_background, set_status};
use crate::Core::{background::Kind::Interactive, help, shell};
use slint::ComponentHandle;
use std::path::PathBuf;

pub(super) fn register(ui: &MainWindow) {
    // Help → KinoChest Help.
    {
        let weak = ui.as_weak();
        ui.on_open_help(move || {
            if let Some(ui) = weak.upgrade() {
                open_help(&ui, help::home);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.global::<AboutData>().on_open_licence(move || {
            if let Some(ui) = weak.upgrade() {
                open_help(&ui, help::licence);
            }
        });
    }
}

fn open_help(ui: &MainWindow, document: fn() -> std::io::Result<PathBuf>) {
    in_background(ui, Interactive, move || {
        let outcome = document()
            .map_err(|err| err.to_string())
            .and_then(|path| shell::open_file(&path).map_err(|err| shell::reason(&err)));
        move |ui: &MainWindow| {
            if let Err(err) = outcome {
                set_status(ui, format!("Could not open the help file: {err}"));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::APP_VERSION;

    #[cfg(test)]
    fn follows_release(previous: &str, current: &str) -> bool {
        fn parts(version: &str) -> Option<(u64, u64, u64)> {
            let mut fields = version.split('.');
            let major = fields.next()?.parse().ok()?;
            let minor = fields.next()?.parse().ok()?;
            let fix = fields.next()?.parse().ok()?;
            (fields.next().is_none() && fix <= 9).then_some((major, minor, fix))
        }
        let (Some((major, minor, fix)), Some((next_major, next_minor, next_fix))) =
            (parts(previous), parts(current))
        else {
            return false;
        };
        if next_major != major {
            return major.checked_add(1) == Some(next_major) && (next_minor, next_fix) == (0, 0);
        }
        if fix == 9 {
            minor.checked_add(1) == Some(next_minor) && next_fix == 0
        } else {
            next_minor == minor && next_fix == fix + 1
        }
    }

    #[test]
    fn bug_fix_digit_advances_through_nine_then_rolls_over() {
        for n in 0..9 {
            assert!(follows_release(
                &format!("1.1.{n}"),
                &format!("1.1.{}", n + 1)
            ));
        }
        assert!(follows_release("1.1.8", "2.0.0"));
        assert!(!follows_release("1.1.8", "3.0.0"));
        assert!(follows_release("1.1.9", "1.2.0"));
        assert!(!follows_release("1.1.8", "1.2.0"));
        assert!(!follows_release("1.1.9", "1.1.10"));
        assert!(!follows_release("1.1.9", "1.2.1"));
        assert!(!follows_release("1.1.2", "1.1.1"));
        assert!(!follows_release("1.1.2", "1.1.2"));
        assert!(!follows_release("1.1.2", "1.1.4"));
    }

    #[test]
    fn release_labels_match_about_and_cargo() {
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(APP_VERSION, version);
        assert!(
            env!("CARGO_PKG_VERSION_PATCH").parse::<u64>().unwrap() <= 9,
            "After bug fix 9, advance the minor version and reset the bug-fix digit to 0"
        );
        let rc = include_str!("../../../assets/kinochest.rc");
        let numeric = format!("{},0", version.replace('.', ","));
        for name in ["FILEVERSION", "PRODUCTVERSION"] {
            assert_eq!(
                rc.lines()
                    .filter(|line| line.trim().starts_with(name))
                    .collect::<Vec<_>>(),
                [format!("{name} {numeric}")]
            );
        }
        for name in ["FileVersion", "ProductVersion"] {
            assert!(rc.contains(&format!(r#""{name}", "{version}\0""#)));
        }
        assert!(rc.contains(r#""FileDescription", "KinoChest\0""#));
        assert!(help::HOME_PAGE.contains(&format!(">KinoChest {version} for Windows</div>")));
        assert!(
            include_str!("../../../REFERENCE.md").starts_with(&format!("# KinoChest v{version} ("))
        );
        let mut releases = include_str!("../../../CHANGELOG.md")
            .lines()
            .filter(|line| line.starts_with("## ["));
        let current = releases.next().expect("missing release heading");
        let date = current
            .strip_prefix(&format!("## [{version}] — "))
            .expect("expected version and date");
        assert!(
            date.len() == 10
                && date
                    .as_bytes()
                    .iter()
                    .enumerate()
                    .all(|(i, &b)| if i == 4 || i == 7 {
                        b == b'-'
                    } else {
                        b.is_ascii_digit()
                    })
        );
        if let Some(previous) = releases.next() {
            let (last_version, _) = previous
                .strip_prefix("## [")
                .unwrap()
                .split_once(']')
                .unwrap();
            assert!(
                follows_release(last_version, version),
                "check release numbering from {last_version} to {version}"
            );
        } else {
            assert_eq!(version, "1.0.0", "the initial release starts the changelog");
        }
    }

    #[test]
    fn about_and_help_share_the_public_licence_and_credits() {
        let panel = include_str!("../MainWindow/about.slint");
        let about = include_str!("../../../Help/about.html");
        for label in [
            "Slint",
            "AXON Next",
            "GNU General Public License",
            "GPLv3",
            "gplv3.png",
            "axon-next.png",
        ] {
            assert!(
                panel.contains(label) && about.contains(label),
                "Missing {label}"
            );
        }
        assert!(panel.contains("AboutData.open-licence()"));
        assert!(include_str!("../../../Cargo.toml").contains("license = \"GPL-3.0-only\""));
        let text = include_str!("../../../LICENSE")
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        assert!(include_str!("../../../Help/licence.html").contains(text.as_str()));
    }
}
