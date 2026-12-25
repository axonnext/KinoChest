//! The offline guide as Setup installs it: KCW_Help.html and the flat Help folder. Every page leads to
//! every other page, every link and picture is there, and the text describes this release. The list
//! of files in REFERENCE.md is checked against the source here as well.
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::LazyLock,
};

const HOME: &str = "KCW_Help.html";

struct Element {
    name: String,
    attributes: BTreeMap<String, String>,
}

impl Element {
    fn get(&self, attribute: &str) -> Option<&str> {
        self.attributes.get(attribute).map(String::as_str)
    }
}

struct Page {
    source: String,
    elements: Vec<Element>,
}

impl Page {
    fn read(path: &str) -> Self {
        static TAG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?s)<([a-zA-Z][a-zA-Z0-9]*)\b([^>]*)>").unwrap());
        static ATTRIBUTE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"([a-zA-Z][a-zA-Z0-9-]*)\s*=\s*"([^"]*)""#).unwrap());
        let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let elements = TAG
            .captures_iter(&source)
            .map(|tag| Element {
                name: tag[1].to_lowercase(),
                attributes: ATTRIBUTE
                    .captures_iter(&tag[2])
                    .map(|a| (a[1].to_lowercase(), a[2].to_owned()))
                    .collect(),
            })
            .collect();
        Self { source, elements }
    }

    fn anchors(&self) -> Vec<&str> {
        self.elements.iter().filter_map(|e| e.get("id")).collect()
    }

    fn text(&self) -> String {
        plain_text(&self.source)
    }
}

/// Words as a reader sees them, in lower case with single spaces.
fn plain_text(source: &str) -> String {
    let words = Regex::new("(?s)<[^>]+>").unwrap().replace_all(source, " ");
    let words = words
        .replace("&nbsp;", " ")
        .replace("&rsquo;", "’")
        .replace("&amp;", "&");
    words
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn files() -> BTreeSet<String> {
    let mut files = BTreeSet::from([HOME.to_owned()]);
    for entry in fs::read_dir("Help").unwrap() {
        files.insert(format!(
            "Help/{}",
            entry.unwrap().file_name().to_str().unwrap()
        ));
    }
    files
}

fn pages() -> BTreeMap<String, Page> {
    files()
        .into_iter()
        .filter(|name| name.ends_with(".html"))
        .map(|name| {
            let page = Page::read(&name);
            (name, page)
        })
        .collect()
}

/// Follows a link from a page to a file in the guide and the place in it.
fn resolve(from: &str, link: &str) -> (String, Option<String>) {
    let (path, anchor) = match link.split_once('#') {
        Some((path, anchor)) => (path, Some(anchor.to_owned())),
        None => (link, None),
    };
    if path.is_empty() {
        return (from.to_owned(), anchor);
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for part in path.split('/') {
        match part {
            "." => (),
            ".." => assert!(
                parts.pop().is_some(),
                "{from} links outside the guide: {link}"
            ),
            part => parts.push(part),
        }
    }
    (parts.join("/"), anchor)
}

#[test]
fn the_home_page_links_to_every_topic_and_no_page_has_a_search_box() {
    let pages = pages();
    let linked: BTreeSet<_> = pages[HOME]
        .elements
        .iter()
        .filter(|e| e.name == "a" && e.get("class").is_none_or(str::is_empty))
        .filter_map(|e| Some(resolve(HOME, e.get("href")?).0))
        .collect();
    let title = Regex::new(r#"<h1 class="topic-title">[^<]+</h1>"#).unwrap();
    assert!(!files().contains("Help/search.js"));
    for (name, page) in &pages {
        assert!(
            page.source.contains(env!("CARGO_PKG_VERSION")),
            "{name} names another version"
        );
        assert!(page.elements.iter().all(|e| e.name != "input"), "{name}");
        for word in ["search.js", "search-label"] {
            assert!(!page.source.contains(word), "{name}: {word}");
        }
        if name != HOME {
            assert!(linked.contains(name), "The home page has no link to {name}");
            assert!(title.is_match(&page.source), "{name} has no title");
        }
    }
}

#[test]
fn every_page_lists_the_whole_guide_and_marks_itself() {
    let pages = pages();
    for (name, page) in &pages {
        let items: Vec<_> = page
            .elements
            .iter()
            .filter(|e| e.name == "a" && e.get("class") == Some("link"))
            .map(|e| {
                (
                    resolve(name, e.get("href").unwrap()).0,
                    e.get("aria-current"),
                )
            })
            .collect();
        let listed: BTreeSet<_> = items.iter().map(|(page, _)| page).collect();
        assert_eq!(listed, pages.keys().collect(), "{name}");
        assert_eq!(items.len(), pages.len(), "{name} lists a page twice");
        let current: Vec<_> = items
            .iter()
            .filter(|(_, current)| *current == Some("page"))
            .map(|(page, _)| page)
            .collect();
        assert_eq!(current, [name]);
    }
}

#[test]
fn links_and_pictures_stay_inside_the_installed_guide() {
    let files = files();
    let pages = pages();
    for (name, page) in &pages {
        let anchors = page.anchors();
        let distinct: BTreeSet<_> = anchors.iter().collect();
        assert_eq!(distinct.len(), anchors.len(), "{name} uses an id twice");
        for element in &page.elements {
            for attribute in ["href", "src", "data-file"] {
                let Some(link) = element.get(attribute) else {
                    continue;
                };
                if element.name == "a" && link.starts_with("https://") {
                    continue;
                }
                let (target, anchor) = resolve(name, link);
                assert!(files.contains(&target), "{name} links to {link}");
                if let Some(anchor) = anchor {
                    assert!(
                        pages[&target].anchors().contains(&anchor.as_str()),
                        "{name} links to {link}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_picture_is_shown_and_described() {
    let mut shown = BTreeSet::new();
    for (name, page) in &pages() {
        for picture in page.elements.iter().filter(|e| e.name == "img") {
            assert!(
                picture.get("alt").is_some(),
                "{name} has a picture without a description"
            );
        }
        // The walkthrough names its pictures in data-file and shows one at a time.
        for element in &page.elements {
            for attribute in ["src", "href", "data-file"] {
                if let Some(link) = element.get(attribute)
                    && link.ends_with(".png")
                {
                    shown.insert(resolve(name, link).0);
                }
            }
        }
    }
    let unused: Vec<_> = files()
        .into_iter()
        .filter(|name| name.ends_with(".png") && !shown.contains(name))
        .collect();
    assert!(unused.is_empty(), "Pictures that no page shows: {unused:?}");
}

/// A caption is a row with its label first. The words after it stay together only as plain text or in
/// one span. Otherwise every bold word becomes a column of its own.
#[test]
fn the_words_of_a_caption_stay_together() {
    let whole = Regex::new(
        r"<figcaption><b>[^<]+</b> (?:[^<]+|<span>(?:[^<]|</?[bi]>)+</span>)</figcaption>",
    )
    .unwrap();
    for (name, page) in &pages() {
        assert_eq!(
            whole.find_iter(&page.source).count(),
            page.source.matches("<figcaption").count(),
            "{name}"
        );
    }
}

/// The files that the tree under "Architecture" in REFERENCE.md names, a folder with a `/` at its
/// end.
fn listed_files(reference: &str) -> Vec<String> {
    let (_, tree) = reference.split_once("```text\nKinoChest/\n").unwrap();
    let (tree, _) = tree.split_once("\n```").unwrap();
    let branch = Regex::new(r"^((?:│   |    )*)(?:├── |└── )(\S.*?)(?: +# .*)?$").unwrap();
    let mut folders: Vec<String> = Vec::new();
    let mut files = Vec::new();
    for line in tree.lines() {
        let found = branch.captures(line).unwrap_or_else(|| panic!("{line}"));
        folders.truncate(found[1].chars().count() / 4);
        for name in found[2].split(", ") {
            files.push(format!("{}{name}", folders.concat()));
        }
        if found[2].ends_with('/') {
            folders.push(found[2].to_string());
        }
    }
    files
}

#[test]
fn the_application_guide_lists_the_source_files() {
    fn walk(folder: &str, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let path = format!("{folder}/{name}");
            if fs::metadata(&path).unwrap().is_dir() {
                walk(&path, found);
            } else {
                found.insert(path);
            }
        }
    }
    let reference = fs::read_to_string("REFERENCE.md").unwrap();
    let listed = listed_files(&reference);
    let once: BTreeSet<_> = listed.iter().collect();
    assert_eq!(once.len(), listed.len(), "a file is listed twice");
    let mut source = BTreeSet::new();
    for folder in ["src/KinoChest", "tests"] {
        walk(folder, &mut source);
    }
    for name in &listed {
        // The arrows are listed together: `scroll-*.svg`.
        let there = match name.split_once('*') {
            Some((start, end)) => source
                .iter()
                .any(|path| path.starts_with(start) && path.ends_with(end)),
            None => fs::exists(name).unwrap(),
        };
        assert!(there, "{name} is listed and does not exist");
    }
    let missing: Vec<_> = source
        .iter()
        .filter(|path| {
            let implied = path.ends_with("/mod.rs")
                || path.ends_with("/tests.rs")
                || path.contains("/tests/");
            !implied
                && !listed.iter().any(|name| match name.split_once('*') {
                    Some((start, end)) => path.starts_with(start) && path.ends_with(end),
                    None => name == *path,
                })
        })
        .collect();
    assert!(missing.is_empty(), "REFERENCE.md does not list {missing:?}");
}

#[test]
fn the_guide_describes_where_kinochest_keeps_its_files_now() {
    let pages = pages();
    let mut sources: BTreeMap<String, String> = pages
        .iter()
        .map(|(name, page)| (name.clone(), page.text()))
        .collect();
    for script in [
        "installer/KinoChest.nsi",
        "installer/wizard.nsh",
        "uninstaller/Uninstaller.nsi",
    ] {
        sources.insert(
            script.into(),
            plain_text(&fs::read_to_string(script).unwrap()),
        );
    }
    for (name, text) in &sources {
        for phrase in [
            "appdata",
            "earlier copy",
            "previous kinochest folder",
            "old library",
            "another copy’s",
            "between copies",
            "earlier locations",
            "older copy",
            "automatic library discovery",
            "hidden storage migration",
        ] {
            assert!(!text.contains(phrase), "{name}: {phrase}");
        }
    }
    for name in [
        "Help/getting-started.html",
        "Help/files.html",
        "installer/KinoChest.nsi",
    ] {
        for word in ["settings.axn2", "data"] {
            assert!(sources[name].contains(word), "{name}: {word}");
        }
    }
}
