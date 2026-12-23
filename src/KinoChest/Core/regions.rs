//! Title suffixes come from the file and provider. They never set a user's location.
use std::{
    collections::HashMap,
    io::{self, Read},
    path::Path,
    sync::OnceLock,
};

type Codes = HashMap<String, String>;
type Table = Result<Codes, &'static str>;

static CODES: OnceLock<Table> = OnceLock::new();

fn valid_code(text: &str) -> bool {
    (2..=3).contains(&text.len()) && text.bytes().all(|c| c.is_ascii_alphabetic())
}

fn parse(data: &str) -> Table {
    use serde_axon::Value;
    let Value::Node(doc) = serde_axon::from_str_value(data.trim_start_matches('\u{feff}'))
        .map_err(|_| "invalid AXON Next document")?
    else {
        return Err("expected axondoc");
    };
    if doc.name != "axondoc" || !doc.children.is_empty() || doc.attributes.len() != 2 {
        return Err("invalid region document");
    }
    let field = |key| {
        doc.attributes
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let Some(Value::Map(rows)) = field("region_codes") else {
        return Err("expected region code map");
    };
    if rows.is_empty() || field("entries").and_then(Value::as_u128) != Some(rows.len() as u128) {
        return Err("incomplete table");
    }
    // AXON rejects duplicate keys. Also reject collisions after case folding.
    let mut result = Codes::with_capacity(rows.len());
    for (alias, code) in rows {
        let (Some(alias), Some(code)) = (alias.as_str(), code.as_str()) else {
            return Err("expected string codes");
        };
        if !valid_code(alias) || code.len() != 2 || !valid_code(code) {
            return Err("malformed code");
        }
        if result
            .insert(alias.to_ascii_uppercase(), code.to_ascii_uppercase())
            .is_some()
        {
            return Err("duplicate code");
        }
    }
    if result.values().any(|code| result.get(code) != Some(code)) {
        return Err("unknown or redirected alias target");
    }
    Ok(result)
}

fn load(dir: &Path) -> Table {
    // User-writable library files are isolated from installer-owned reference tables.
    let path = dir.join("resources").join("region-codes.axn2");
    let problem = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => "missing file",
        io::ErrorKind::PermissionDenied => "access denied",
        _ => "unreadable file",
    };
    // Only regular files are valid reference tables. A pipe could otherwise
    // leave startup waiting indefinitely for a writer.
    if !path.metadata().map_err(problem)?.is_file() {
        return Err("expected a file");
    }
    let mut text = String::new();
    // More than enough for all possible two- and three-letter aliases.
    const MAX_BYTES: u64 = 1024 * 1024;
    std::fs::File::open(path)
        .map_err(problem)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(problem)?;
    if text.len() as u64 > MAX_BYTES {
        return Err("oversized file");
    }
    parse(&text)
}

pub(crate) fn initialise(dir: &Path) -> Option<String> {
    let table = CODES.get_or_init(|| load(dir));
    table.as_ref().err().map(|why| {
        format!(
            "Region aliases unavailable ({why}). Repair KinoChest to restore region-codes.axn2 and restart. Direct two-letter matches still work."
        )
    })
}

fn codes() -> Option<&'static Codes> {
    // Unit tests start at the project root and do not run main().
    #[cfg(test)]
    CODES.get_or_init(|| load(Path::new(env!("CARGO_MANIFEST_DIR"))));
    CODES.get()?.as_ref().ok()
}

fn resolve<'a>(table: Option<&'a Codes>, code: &'a str) -> Option<&'a str> {
    if !valid_code(code) {
        return None;
    }
    // Without the reference file, retain a possible title suffix for the
    // provider. Never invent an expansion for it.
    match table {
        Some(map) => map.get(&code.to_ascii_uppercase()).map(String::as_str),
        None => Some(code),
    }
}

pub(crate) fn canonical(code: &str) -> Option<&str> {
    resolve(codes(), code).filter(|origin| origin.len() == 2)
}

pub(crate) fn possible_suffix(code: &str) -> bool {
    resolve(codes(), code).is_some()
}

fn matches_in(table: Option<&Codes>, suffix: &str, origin: &str) -> bool {
    origin.len() == 2
        && valid_code(origin)
        && (suffix.eq_ignore_ascii_case(origin)
            || resolve(table, suffix).is_some_and(|code| code.eq_ignore_ascii_case(origin)))
}

pub(crate) fn matches(suffix: &str, origin: &str) -> bool {
    matches_in(codes(), suffix, origin)
}

#[cfg(test)]
pub(crate) fn aliases() -> impl Iterator<Item = (&'static str, &'static str)> {
    codes()
        .expect("the distribution needs its region code map")
        .iter()
        .map(|(alias, code)| (alias.as_str(), code.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_aliases_are_unambiguous_and_do_not_supply_a_default() {
        let codes = codes().expect("the distribution needs its region code map");
        assert!(!codes.is_empty());
        for (alias, code) in codes {
            assert_eq!(canonical(code), Some(code.as_str()));
            assert!(matches(alias, code));
        }
        assert_eq!(canonical(""), None);
        assert!(!matches("?", "?"));
        assert!(!matches("", ""));
    }

    #[test]
    fn a_broken_table_cannot_silently_replace_a_good_mapping() {
        for bad in [
            "",
            r#"other{entries:1 region_codes:{XX:"XX"}}"#,
            r#"axondoc{entries:1 region_codes:{XX:"XX"} extra:true}"#,
            r#"axondoc{entries:1 region_codes:{XX:"XX"} child{}}"#,
            r#"axondoc{region_codes:{XX:"XX"}}"#,
            r#"axondoc{entries:1}"#,
            r#"axondoc{entries:1 region_codes:{XX:"XX"}"#,
            r#"axondoc{entries:1 region_codes:{XX:123}}"#,
            r#"axondoc{entries:2 region_codes:{XX:"XX" XX:"XY"}}"#,
            r#"axondoc{entries:2 region_codes:{XX:"XX" xx:"XX"}}"#,
            r#"axondoc{entries:1 region_codes:{XXX:"XX"}}"#,
            r#"axondoc{entries:2 region_codes:{XX:"XY" XY:"XX"}}"#,
            r#"axondoc{entries:1 region_codes:{"X!":"XX"}}"#,
            r#"axondoc{entries:1 region_codes:{XX:"XXX"}}"#,
            r#"axondoc{entries:2 region_codes:{XX:"XX"}}"#,
            r#"axondoc{entries:1 entries:1 region_codes:{XX:"XX"}}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn region_table_accepts_bom_and_windows_line_endings() {
        let table = parse(
            "\u{feff}axondoc{\r\n  entries:2\r\n  region_codes:{xx:\"XX\" Xxx:\"xx\"}\r\n}\r\n",
        )
        .unwrap();
        assert!(matches_in(Some(&table), "XXX", "xx"));
        assert_eq!(resolve(Some(&table), "XY"), None);
    }

    #[test]
    fn missing_data_preserves_suffixes_without_guessing_a_country() {
        assert_eq!(resolve(None, "XX"), Some("XX"));
        assert_eq!(resolve(None, "XXX"), Some("XXX"));
        assert_eq!(resolve(None, "1080"), None);
        assert!(matches_in(None, "xY", "XY"));
        assert!(!matches_in(None, "XXX", "XX"));
        assert!(!matches_in(None, "XY", "XX"));
    }
}
