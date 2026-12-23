//! The name and year shown when the pointer rests on a title.
use crate::Core::shelf;
use slint::SharedString;

/// Only the name and one year belong in a media tooltip. The year on the
/// poster itself is optional even when the catalogue knows it.
pub(super) fn title_tooltip(title: &str, year: u32, from_file: bool) -> SharedString {
    tooltip_text(title, year, from_file).into()
}

pub(super) fn tooltip_text(title: &str, year: u32, from_file: bool) -> String {
    let title = title.trim();
    let parsed = (from_file && crate::Core::models::video_search_name(title)).then(|| {
        // A missing catalogue title can fall back to a raw video filename.
        let file = title.rsplit(['/', '\\']).next().unwrap_or(title);
        crate::Core::parser::parse_video_path(std::path::Path::new(file), None)
    });
    // Keep catalogue dates authoritative. An untitled movie can still
    // carry a release year in the same filename that supplied its name.
    let year = if year == 0 {
        parsed
            .as_ref()
            .filter(|file| !file.is_episode())
            .and_then(|file| file.year.as_deref())
            .map_or(0, shelf::year_number)
    } else {
        year
    };
    let mut name = parsed.as_ref().map_or(title, |file| &file.title).to_owned();
    if name.contains(['\r', '\n', '\t']) {
        name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if year != 0 && !name.is_empty() {
        let suffix = format!(" ({year})");
        if !name.ends_with(&suffix) {
            name.push_str(&suffix);
        }
    }
    name
}

/// Use the same series year as Episode Info. An unnamed episode inherits
/// the series tooltip instead of exposing a season code or filename.
pub(super) fn episode_tooltip(name: &str, show: (&SharedString, u32)) -> SharedString {
    match crate::Core::models::episode_title(name) {
        Some(name)
            if matches!(
                shelf::TvSearch::new(name),
                shelf::TvSearch::Text | shelf::TvSearch::NumericTitle
            ) =>
        {
            title_tooltip(name, show.1, false)
        }
        _ => show.0.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_tooltips_have_no_extra_lines_or_empty_or_repeated_years() {
        for (name, year, expected) in [
            ("  1917  ", 2019, "1917 (2019)"),
            ("Catch-22", 0, "Catch-22"),
            ("Kino (2004)", 2004, "Kino (2004)"),
            ("One\r\nTwo", 1998, "One Two (1998)"),
            ("François & Zoë", 2001, "François & Zoë (2001)"),
            ("Home.MOV", 2022, "Home.MOV (2022)"),
        ] {
            assert_eq!(title_tooltip(name, year, false).as_str(), expected);
        }
        assert_eq!(
            title_tooltip(r"C:\Folder\Arrival.2016.1080p.mkv", 2016, true).as_str(),
            "Arrival (2016)"
        );
    }
}
