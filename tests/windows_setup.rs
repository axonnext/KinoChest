//! KinoChest Setup and the uninstaller that it carries, two programs: what their scripts say, do and
//! leave alone. installer/build.ps1 compiles the scripts. These checks read them on any system.
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use toml::Table;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const UNINSTALLER: &str = "Uninstall KinoChest.exe";

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A script with the part that both programs share in its place.
fn script(path: &str) -> String {
    let (own, include) = (read(path), "!include \"wizard.nsh\"\n");
    assert_eq!(own.matches(include).count(), 1, "{path}");
    own.replace(include, &read("installer/wizard.nsh"))
}

fn setup() -> String {
    script("installer/KinoChest.nsi")
}

fn uninstaller() -> String {
    script("uninstaller/Uninstaller.nsi")
}

fn before<'a>(text: &'a str, end: &str) -> &'a str {
    text.split_once(end)
        .unwrap_or_else(|| panic!("No {end:?}"))
        .0
}

fn after<'a>(text: &'a str, start: &str) -> &'a str {
    text.split_once(start)
        .unwrap_or_else(|| panic!("No {start:?}"))
        .1
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    before(after(text, start), end)
}

fn function<'a>(script: &'a str, name: &str) -> &'a str {
    between(script, &format!("Function {name}\n"), "FunctionEnd")
}

fn section<'a>(script: &'a str, name: &str) -> &'a str {
    between(script, &format!("Section \"{name}\"\n"), "SectionEnd")
}

fn at(text: &str, part: &str) -> usize {
    text.find(part).unwrap_or_else(|| panic!("No {part:?}"))
}

fn has(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "No {part:?}");
    }
}

fn has_none(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(!text.contains(part), "Unexpected {part:?}");
    }
}

fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).unwrap().is_match(text)
}

fn captures(pattern: &str, text: &str) -> Vec<String> {
    let pattern = Regex::new(pattern).unwrap();
    pattern
        .captures_iter(text)
        .map(|c| c[1].to_owned())
        .collect()
}

#[test]
fn every_part_of_the_release_has_the_same_version_and_licence() {
    for folder in [".", "installer/engine", "uninstaller/engine"] {
        let manifest: Table = read(&format!("{folder}/Cargo.toml")).parse().unwrap();
        let package = &manifest["package"];
        assert_eq!(package["version"].as_str(), Some(VERSION), "{folder}");
        assert_eq!(
            package["license"].as_str(),
            Some("GPL-3.0-only"),
            "{folder}"
        );
        let lock: Table = read(&format!("{folder}/Cargo.lock")).parse().unwrap();
        let locked: Vec<_> = lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["name"] == package["name"] && p.get("source").is_none())
            .map(|p| p["version"].as_str().unwrap())
            .collect();
        assert_eq!(locked, [VERSION], "{folder}");
    }
    let resource = read("assets/kinochest.rc");
    let numbers = format!("{},0", VERSION.replace('.', ","));
    has(
        &resource,
        &[
            &format!("\nFILEVERSION {numbers}\n"),
            &format!("\nPRODUCTVERSION {numbers}\n"),
            &format!("\"FileVersion\", \"{VERSION}\\0\""),
            &format!("\"ProductVersion\", \"{VERSION}\\0\""),
        ],
    );
    let changes = captures(r"(?m)^## \[(\d+\.\d+\.\d+)\]", &read("CHANGELOG.md"));
    assert_eq!(changes.first().map(String::as_str), Some(VERSION));
    has(
        &read("README.md"),
        &[&format!("KinoChest-{VERSION}-Windows-x64-Setup.exe")],
    );
}

#[test]
fn messages_before_the_window_opens_follow_the_displays_scaling() {
    has(
        &read("assets/kinochest.rc"),
        &["\n1 24 \"kinochest.manifest\"\n"],
    );
    has(
        &read("assets/kinochest.manifest"),
        &[
            ">PerMonitorV2, PerMonitor</dpiAwareness>",
            "name=\"Microsoft.Windows.Common-Controls\" version=\"6.0.0.0\"",
        ],
    );
}

#[test]
fn setup_installs_the_licence_the_notices_help_and_the_reference_table() {
    let licence = read("LICENSE");
    has(
        &licence,
        &[
            "GNU GENERAL PUBLIC LICENSE",
            "Version 3, 29 June 2007",
            "END OF TERMS AND CONDITIONS",
        ],
    );
    let notices = read("THIRD-PARTY-NOTICES.txt");
    has(
        &notices,
        &[&format!("KinoChest {VERSION}"), "Slint", "AXON Next"],
    );
    for name in ["Help/licence.html", "Help/gplv3.png", "Help/axon-next.png"] {
        assert!(fs::metadata(name).unwrap().is_file(), "{name}");
    }
    has(
        &setup(),
        &[
            r#""payload\KinoChest-GPLv3.txt""#,
            r#""payload\THIRD-PARTY-NOTICES.txt""#,
            r#""payload\KCW_Help.html""#,
            r#"File "payload\Help\*""#,
            r#""payload\resources\region-codes.axn2""#,
            r#""payload\resources\LICENSE-UNICODE.txt""#,
        ],
    );
}

#[test]
fn both_programs_carry_this_release_and_run_on_64_bit_windows_only() {
    for script in [setup(), uninstaller()] {
        has(
            &script,
            &[
                "\nTarget amd64-unicode\n",
                "\nVIProductVersion \"${KC_RELEASE}.0\"\n",
                "\nVIAddVersionKey \"FileVersion\" \"${KC_RELEASE}\"\n",
                "\nVIAddVersionKey \"ProductVersion\" \"${KC_RELEASE}\"\n",
                "\n!ifndef KC_RELEASE\n !error ",
            ],
        );
        // The build passes the release. A number written into a script would go out of date.
        assert!(!matches(
            r"(?m)^!define KC_(RELEASE|HIGH|FIX|FILES|BYTES)\b",
            &script
        ));
        has_none(&script, &[VERSION, "@PUBLIC@"]);
    }
}

#[test]
fn custom_pages_leave_room_above_the_footer() {
    // MUI2 gives a custom page 300 x 140 dialog units. The last 8 stay empty, because Windows font
    // scaling can otherwise leave part of a line showing there.
    let scripts = [setup(), uninstaller()];
    for script in &scripts {
        has(script, &["nsDialogs::Create 1018"]);
    }
    let script = scripts.concat();
    let pages: BTreeSet<_> = captures(r"(?m)^(?:Uninst)?Page custom (\S+)", &script)
        .into_iter()
        .collect();
    let expected = [
        "operations",
        "readiness",
        "library",
        "review",
        "results",
        "un.checks",
    ];
    assert_eq!(pages, expected.map(String::from).into());
    let caption = captures(
        r"100% (\d+)u",
        between(&script, "!macro caption ", "!macroend"),
    )[0]
    .clone();
    let unit = |text: &str| -> i32 {
        if text == "100%" {
            300
        } else {
            text.trim_end_matches('u').parse().unwrap()
        }
    };
    for page in expected {
        let body = function(&script, page);
        has(body, &["!insertmacro panel"]);
        let mut placed: Vec<[i32; 4]> = Vec::new();
        for line in body.lines().map(str::trim) {
            let words: Vec<_> = line.split_whitespace().collect();
            let [x, y, width, height] = match words[..] {
                ["!insertmacro", "caption", y, ..] => [0, unit(y), 300, unit(&caption)],
                ["!insertmacro", "text" | "report", y, height, ..] => {
                    [0, unit(y), 300, unit(height)]
                }
                [create, x, y, width, height, ..] if create.starts_with("${NSD_Create") => {
                    [unit(x), unit(y), unit(width), unit(height)]
                }
                _ => continue,
            };
            let area = [x, y, x + width, y + height];
            assert!(0 <= x && x < area[2] && area[2] <= 300, "{page}: {line}");
            assert!(0 <= y && y < area[3] && area[3] <= 132, "{page}: {line}");
            // Each kind of library shows its own caption in the same place.
            if page == "library" && y == 0 && placed.contains(&area) {
                continue;
            }
            for other in &placed {
                let apart = area[0] > other[2]
                    || area[1] > other[3]
                    || area[2] < other[0]
                    || area[3] < other[1];
                assert!(apart, "{page}: {line} covers {other:?}");
            }
            placed.push(area);
        }
        assert!(placed.len() >= 3, "{page}");
    }
}

#[test]
fn an_update_differs_from_maintenance_and_from_a_first_installation() {
    let script = setup();
    let start = function(&script, ".onInit");
    has(start, &["StrCpy $welcomeTitle \"$mode\""]);
    let update = between(start, "${If} $mode == \"Update KinoChest\"", "${ElseIf}");
    has(
        update,
        &[
            "StrCpy $windowMode \"Update\"",
            "StrCpy $action \"update\"",
            "Installed   $installed",
            "New version   ${KC_RELEASE}",
            "Your settings and data stay unchanged.",
        ],
    );
    let library = function(&script, "library");
    has(
        before(library, "Abort"),
        &["$mode != \"Install KinoChest\""],
    );
    has(
        library,
        &[
            "Keep the installed library",
            "Your video files stay where they are.",
        ],
    );
    assert_eq!(library.matches("${FileExists}").count(), 1);
    has(library, &[r#""$INSTDIR\data\catalogue\*.*""#]);
    let review = function(&script, "review");
    has(
        between(review, "${Case} \"update\"", "${Break}"),
        &[
            "nextText \"&Update\"",
            "StrCpy $progressTitle \"Updating KinoChest\"",
        ],
    );
    has(
        review,
        &[
            "Confirm the version change.",
            "Settings, catalogue, API keys and posters stay unchanged.",
        ],
    );
    has(
        &script,
        &[
            "StrCpy $resultTitle \"KinoChest updated\"",
            "KinoChest ${KC_RELEASE} installed",
            r#"preflight "$INSTDIR" update"#,
            r#"engine.exe" update "$INSTDIR"'"#,
        ],
    );
    has_none(&script, &[r#"engine.exe" update "$INSTDIR" "$EXEDIR"#]);
    let install = section(&script, "KinoChest");
    let branch = before(install, "!insertmacro execute update")
        .rsplit("${If}")
        .next()
        .unwrap();
    has(branch, &["$action == \"update\""]);
    has_none(branch, &["execute repair"]);
    has(function(&script, "inspect"), &["Call diskSpace"]);
}

#[test]
fn setup_asks_to_close_kinochest_only_while_it_is_open() {
    let script = setup();
    let start = function(&script, ".onInit");
    has_none(start, &["Close KinoChest"]);
    assert_eq!(
        start
            .matches("Select Next to check for open files.")
            .count(),
        1
    );
    let (first, then) = function(&script, "updateChecks")
        .split_once("Call inspect")
        .unwrap();
    has(first, &["EnableWindow $btn 0"]);
    let (blocked, ready) = then.split_once("${Else}").unwrap();
    has(blocked, &["$liveStatus != 0"]);
    has_none(blocked, &["EnableWindow $btn 1"]);
    has(ready, &["EnableWindow $btn 1"]);
    has(function(&script, "retryChecks"), &["Call updateChecks"]);
}

#[test]
fn setup_looks_again_before_it_writes_anything() {
    let script = setup();
    let validate = function(&script, "validate");
    has(
        validate,
        &[
            r#"ReadRegStr $registered HKLM "${REG}" "InstallLocation""#,
            r#"IfFileExists "$INSTDIR\kinochest.exe" probeInstalled upgrade"#,
        ],
    );
    has(after(validate, "probeInstalled:"), &["IntCmpU $0"]);
    let install = section(&script, "KinoChest");
    let checks = before(install, "File \"payload");
    has(
        checks,
        &[
            "$initialMode != ",
            "$initialInstalled != ",
            "$initialLocation != ",
            "$initialUnknown != ",
        ],
    );
    assert!(at(checks, "Call validate") < at(checks, "Call inspect"));
    has(install, &["SetErrorLevel 14"]);
    has(
        &script,
        &["GetDiskFreeSpaceExW", r#"preflight "$INSTDIR" repair"#],
    );
    assert!(at(install, r#"verify "$INSTDIR""#) < at(install, "WriteRegStr HKLM"));
}

#[test]
fn versions_are_compared_as_numbers_and_an_older_setup_stops() {
    let script = setup();
    let validate = function(&script, "validate");
    let registered = at(validate, r#"ReadRegStr $2 HKLM "${REG}" "DisplayVersion""#);
    let compared = at(validate, r#"${VersionCompare} "$2" "${KC_RELEASE}" $3"#);
    let missing = at(validate, r#"IfFileExists "$INSTDIR\kinochest.exe" 0 done"#);
    assert!(registered < compared && compared < missing);
    has(
        &validate[compared..missing],
        &["${If} $3 == 1\n Goto newer"],
    );
    has(
        validate,
        &[
            "IntCmpU $0 ${KC_HIGH} low upgrade newer",
            "IntCmpU $5 ${KC_FIX} repair upgrade newer",
            "IntOp $5 $1 >> 16",
            "StrCpy $installed \"$3.$4.$5\"",
            "repair:\n StrCpy $mode \"Repair KinoChest\"",
        ],
    );
    has_none(validate, &["$1 & 0xFFFF"]);
    has(after(validate, "newer:"), &["SetErrorLevel 13"]);
    has_none(&script, &["$installed == \"${KC_RELEASE}\""]);
    has(
        &script,
        &[r#"WriteRegStr HKLM "${REG}" "DisplayVersion" "${KC_RELEASE}""#],
    );
}

#[test]
fn setup_offers_to_open_kinochest_but_never_a_folder() {
    let script = setup();
    has_none(
        &script.replace('&', "").to_lowercase(),
        &[
            "open file location",
            "open program folder",
            "open the installation folder",
            "openfolder",
            "mui_finishpage_showreadme",
            "explorer.exe",
            "execshell",
        ],
    );
    let finish = between(
        &script,
        "Page custom results\n",
        "!insertmacro MUI_PAGE_FINISH",
    );
    for option in [
        "MUI_FINISHPAGE_RUN",
        "MUI_FINISHPAGE_RUN_NOTCHECKED",
        "MUI_FINISHPAGE_RUN_TEXT \"&Open KinoChest\"",
        "MUI_FINISHPAGE_RUN_FUNCTION openKinoChest",
        "MUI_PAGE_CUSTOMFUNCTION_SHOW finishOptions",
    ] {
        assert!(
            finish
                .lines()
                .any(|line| line == format!("!define {option}")),
            "{option}"
        );
    }
    has_none(
        after(&script, "!insertmacro MUI_PAGE_FINISH"),
        &["MUI_FINISHPAGE_RUN"],
    );
    has_none(&script, &["Call openKinoChest"]);
    assert!(!matches(r"(?im)^\s*Exec(?:Wait|Shell)?\s", &script));
    // Setup runs as administrator. Its engine asks the desktop to open KinoChest instead.
    let command =
        r#"nsExec::ExecToStack /TIMEOUT=10000 '"$PLUGINSDIR\engine.exe" open "$INSTDIR"'"#;
    assert_eq!(script.matches(command).count(), 1);
    let (first, then) = function(&script, "openKinoChest")
        .split_once(command)
        .unwrap();
    has(
        first,
        &["${Silent}", "$canOpen != 1", "Return", "StrCpy $canOpen 0"],
    );
    has(then, &["MessageBox"]);
    assert!(!matches(r"\b(?:Abort|Quit|SetErrorLevel)\b", then));
}

#[test]
fn only_a_finished_installation_offers_to_open_kinochest() {
    let script = setup();
    has(
        function(&script, "finishOptions"),
        &["$canOpen != 1", "ShowWindow $mui.FinishPage.Run ${SW_HIDE}"],
    );
    assert_eq!(script.matches("StrCpy $canOpen 1").count(), 1);
    let (first, then) = section(&script, "KinoChest")
        .split_once("StrCpy $canOpen 1")
        .unwrap();
    assert!(at(first, "StrCpy $canOpen 0") < at(first, "Call validate"));
    for action in ["check", "links"] {
        let branch = first
            .rsplit(&format!("${{If}} $action == \"{action}\""))
            .next()
            .unwrap();
        has(
            before(branch, "DetailPrint \"Unpacking"),
            &["Goto finished"],
        );
    }
    let shortcuts = first.rfind("Call shortcuts").unwrap();
    for step in [
        "!insertmacro execute install",
        "!insertmacro execute update",
        "!insertmacro execute repair",
        r#"verify "$INSTDIR""#,
        "WriteRegStr HKLM",
    ] {
        assert!(at(first, step) < shortcuts, "{step}");
    }
    has(
        before(then, "Settings or a library folder"),
        &["StrCpy $canOpen 0"],
    );
}

#[test]
fn checking_files_and_restoring_shortcuts_install_nothing() {
    let script = setup();
    let install = section(&script, "KinoChest");
    has(&script, &["\"/VERIFY\""]);
    for (action, shortcuts) in [("check", false), ("links", true)] {
        let start = format!("${{If}} $action == \"{action}\"");
        let branch = before(install.rsplit_once(&start).unwrap().1, "Goto finished");
        has_none(
            branch,
            &["File \"payload", "!insertmacro execute", "WriteReg"],
        );
        assert_eq!(branch.contains("Call shortcuts"), shortcuts, "{action}");
    }
    has(install, &["SetErrorLevel 4"]);
}

#[test]
fn setup_installs_the_uninstaller_and_removes_nothing_itself() {
    let script = setup();
    has_none(
        &script,
        &[
            "WriteUninstaller",
            "UninstPage",
            "MUI_UNPAGE",
            "Section \"Uninstall\"",
            "RMDir",
            "DeleteReg",
        ],
    );
    assert!(!matches(r"(?m)^\s*(?:Delete|Function un\.)", &script));
    // The shared part explains itself with "removes". No text that Setup shows may offer it.
    assert!(!matches(r#"(?im)^[^;\n]*"[^"\n]*\bremov"#, &script));
    has(
        section(&script, "KinoChest"),
        &[
            &format!(r#""payload\{UNINSTALLER}""#),
            &format!(r#"WriteRegStr HKLM "${{REG}}" "UninstallString" '"$INSTDIR\{UNINSTALLER}"'"#),
            &format!(
                r#"WriteRegStr HKLM "${{REG}}" "QuietUninstallString" '"$INSTDIR\{UNINSTALLER}" /S'"#
            ),
        ],
    );
    has(
        &read("installer/engine/src/main.rs"),
        &[&format!("const UN: &str = \"{UNINSTALLER}\";")],
    );
    has(
        &read("installer/package.ps1"),
        &[&format!("$UninstallerName = '{UNINSTALLER}'")],
    );
}

#[test]
fn the_start_menu_has_kinochest_its_uninstaller_and_help() {
    let script = setup();
    let names: BTreeMap<_, _> = Regex::new(r#"(?m)^!define ((?:START|DESKTOP)_\w+) "(.+)"$"#)
        .unwrap()
        .captures_iter(&script)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
        .collect();
    assert_eq!(names["START_FOLDER"], r"$SMPROGRAMS\KinoChest");
    let links: Vec<_> = Regex::new(r#"(?m)^ CreateShortcut "\$\{(\w+)\}" "\$INSTDIR\\([^"]+)"$"#)
        .unwrap()
        .captures_iter(&script)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
        .collect();
    let expected = [
        ("DESKTOP_KINOCHEST", "kinochest.exe"),
        ("START_KINOCHEST", "kinochest.exe"),
        ("START_UNINSTALL", UNINSTALLER),
        ("START_HELP", "KCW_Help.html"),
    ];
    assert_eq!(
        links,
        expected.map(|(link, file)| (link.to_owned(), file.to_owned()))
    );
    assert_eq!(script.matches("CreateShortcut").count(), links.len());
    let shown: Vec<_> = links[1..]
        .iter()
        .map(|(link, _)| {
            let name = names[link].strip_prefix(r"${START_FOLDER}\").unwrap();
            name.strip_suffix(".lnk")
                .unwrap()
                .replace("${U+00A0}", "\u{a0}")
        })
        .collect();
    // Windows leaves out an entry whose name begins with "Uninstall" and an ordinary space.
    assert_eq!(shown, ["KinoChest", "Uninstall\u{a0}KinoChest", "Help"]);
}

#[test]
fn only_a_first_installation_looks_at_the_program_beside_setup() {
    let script = setup();
    let execute = between(&script, "!macro execute action", "!macroend");
    let install = between(execute, "!else if \"${action}\" == \"install\"", "!else");
    has(install, &[r#"install "$INSTDIR" "$EXEDIR\kinochest.exe""#]);
    assert_eq!(script.matches(r"$EXEDIR\kinochest.exe").count(), 1);
    has(execute, &[r#"engine.exe" ${action} "$INSTDIR"'"#]);
}

#[test]
fn the_uninstaller_is_a_program_of_its_own() {
    let script = uninstaller();
    let own = after(&script, "!include Integration.nsh\n");
    assert!(!matches(r#"(?m)^[^;\n]*"[^"\n]*\bSetup\b"#, own));
    has_none(own, &["CreateShortcut", "WriteReg", "payload", "MUI_PAGE_"]);
    // NSIS writes an uninstaller only from an installer. That wrapper stays in the build folder.
    assert_eq!(own.matches("WriteUninstaller").count(), 1);
    assert_eq!(own.matches("!uninstfinalize").count(), 2);
    assert_eq!(
        own.matches(&format!("\"%1\" \"{UNINSTALLER}\"' = 0"))
            .count(),
        2
    );
}

#[test]
fn the_uninstaller_says_what_it_removes_and_what_it_leaves() {
    let script = uninstaller();
    has(
        between(&script, "!define MUI_WELCOMEPAGE_TEXT ", "\n"),
        &[
            "The application and its folders",
            "Settings and API keys",
            "Library catalogues and watched history",
            "Cached posters and other application data",
            "Desktop and Start menu shortcuts",
            "Registry entries and installation records",
            "Your movie and television files remain untouched.",
        ],
    );
    has(
        between(&script, "!define MUI_UNCONFIRMPAGE_TEXT_TOP ", "\n"),
        &[
            "settings",
            "API keys",
            "catalogues",
            "watched history",
            "exports",
            "posters",
            "It cannot be undone.",
        ],
    );
}

#[test]
fn the_uninstaller_removes_everything_that_setup_makes() {
    let (setup, script) = (setup(), uninstaller());
    let uninstall = section(&script, "Uninstall");
    let removal = at(uninstall, "engine.exe\" remove");
    for shortcut in captures(r#"CreateShortcut "([^"]+)""#, &setup) {
        // Windows finds a pinned icon through its shortcut, while the program is still there.
        assert!(
            at(uninstall, &format!("${{UnpinShortcut}} \"{shortcut}\"")) < removal,
            "{shortcut}"
        );
    }
    for step in [
        r#"Delete /REBOOTOK "${DESKTOP_KINOCHEST}""#,
        r#"RMDir /r /REBOOTOK "${START_FOLDER}""#,
        r#"DeleteRegKey HKLM "${REG}""#,
    ] {
        assert!(at(uninstall, step) > removal, "{step}");
    }
    assert_eq!(captures(r"(?m)^\s*(Delete|RMDir)\b", &script).len(), 2);
    let keys: BTreeSet<_> = captures(r"(?m)^\s*WriteReg\w+ (\S+ \S+)", &setup)
        .into_iter()
        .collect();
    assert_eq!(keys, BTreeSet::from(["HKLM \"${REG}\"".to_owned()]));
}

#[test]
fn the_uninstaller_works_from_any_folder_but_only_on_kinochests() {
    let script = uninstaller();
    let start = function(&script, "un.onInit");
    assert!(
        at(start, "!insertmacro guard")
            < at(start, r#"StrCpy $INSTDIR "$PROGRAMFILES64\KinoChest""#)
    );
    assert_eq!(
        captures(r"nsExec::ExecToStack '([^']+)'", &script),
        [
            r#""$PLUGINSDIR\engine.exe" check"#,
            r#""$PLUGINSDIR\engine.exe" remove"#
        ]
    );
    let uninstall = section(&script, "Uninstall");
    let checks = before(uninstall, "engine.exe\" remove'");
    has(checks, &["Call un.look", "SetErrorLevel 16"]);
}

#[test]
fn the_uninstaller_knows_the_same_videos_as_kinochest() {
    let shared = "src/KinoChest/Core/video_files.rs";
    has(
        &read("uninstaller/engine/src/main.rs"),
        &[&format!("#[path = \"../../../{shared}\"]")],
    );
    assert!(fs::metadata(shared).unwrap().is_file());
}

#[test]
fn files_in_use_wait_for_a_restart_that_the_uninstaller_never_forces() {
    let script = uninstaller();
    let uninstall = section(&script, "Uninstall");
    has(
        &read("uninstaller/engine/src/main.rs"),
        &["const RESTART: u8 = 7;"],
    );
    has(
        between(uninstall, "${If} $status == 7", "${ElseIf}"),
        &["SetRebootFlag true"],
    );
    has(
        after(uninstall, "${If} ${RebootFlag}"),
        &["SetErrorLevel 3010"],
    );
    has(&script, &["!define MUI_FINISHPAGE_NOREBOOTSUPPORT"]);
    assert!(!matches(r"(?im)^\s*Reboot\b", &script));
}

#[test]
fn setup_and_the_uninstaller_never_run_together_and_both_clean_up() {
    for script in [setup(), uninstaller()] {
        assert_eq!(script.matches(r#"w "Global\KinoChestSetup""#).count(), 1);
        assert_eq!(script.matches("!insertmacro guard").count(), 1);
        // A program cannot delete the folder it works in. Each unpacking step leaves it again.
        for part in script.split("SetOutPath \"$PLUGINSDIR").skip(1) {
            let next = captures(r#"SetOutPath "([^"]+)""#, part);
            let ends = next.first().map(String::as_str) == Some("$TEMP");
            assert!(ends || part.starts_with("\\payload"), "{}", &part[..60]);
        }
    }
    // The engine works from the list of files that the build packs beside it.
    has(
        function(&setup(), ".onInit"),
        &["File \"manifest.txt\"\n SetOutPath \"$TEMP\""],
    );
}
