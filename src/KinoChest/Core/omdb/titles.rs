//! Comparing titles: spelling, sequels and franchises.
use super::*;

/// A loose title match needs one occurrence for each word in the normalized query.
pub(crate) fn has_every_word(name: Option<&str>, wanted: &str) -> bool {
    let Some(name) = name else { return false };
    let comparable = comparable_title(name);
    let mut counts = HashMap::<&str, usize>::new();
    for word in comparable.split_whitespace() {
        *counts.entry(word).or_default() += 1;
    }
    !wanted.is_empty()
        && wanted.split_whitespace().all(|word| {
            let Some(count) = counts.get_mut(word).filter(|count| **count > 0) else {
                return false;
            };
            *count -= 1;
            true
        })
}

/// A title as it is compared when matching: its letters' case ignored as search ignores it
/// ([`crate::Core::shelf::search_key`]: every case variant and both spellings of an accent compare
/// equal, `ß` with `SS`), `&` read as `and`, apostrophes dropped, other punctuation read as
/// spaces, and a leading article left out. `Cutter's Way` and `Cutters Way` compare equal, as do
/// `The Killer Robots! Crash and Burn` and `The Killer Robots Crash And Burn`, and `The Office`
/// and `Office`.
pub(crate) fn comparable_title(title: &str) -> String {
    let lower = crate::Core::shelf::search_key(title).replace('&', " and ");
    let spaced: String = lower
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}' | '\u{2018}'))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = spaced.split_whitespace().collect();
    let words = match words.as_slice() {
        [article, rest @ ..] if !rest.is_empty() && matches!(*article, "the" | "a" | "an") => rest,
        all => all,
    };
    words.join(" ")
}

/// The first four-digit year in OMDb's `Year` (`2003`, `2008–2013`, `2019–`) or in a date
/// (`1999-03-31`).
pub(crate) fn first_year_in(text: &str) -> Option<u32> {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    calendar_year(&digits)
        .then(|| digits.parse().ok())
        .flatten()
}

/// What a movie lookup must not settle for unless the title is the very one wanted: a short,
/// a talk show, a reality show, news, or a game show.
pub(super) fn is_minor_work(title: &OmdbTitleResponse) -> bool {
    let genre = title.genre.as_deref().unwrap_or("");
    ["Short", "Talk-Show", "Reality-TV", "News", "Game-Show"]
        .iter()
        .any(|minor| {
            genre
                .split(',')
                .any(|g| g.trim().eq_ignore_ascii_case(minor))
        })
        || runtime_minutes(title).is_some_and(|m| m < 40)
}

/// `Cutter's Way` for `Cutters Way`: release names drop the apostrophe of a possessive first
/// word. `None` when the first word does not end in `s`.
pub(crate) fn possessive_first_word(title: &str) -> Option<String> {
    let (first, rest) = title.trim().split_once(' ')?;
    let stem = first
        .strip_suffix('s')
        .or_else(|| first.strip_suffix('S'))?;
    let plain = stem.chars().count() >= 3
        && stem.chars().all(char::is_alphabetic)
        && !matches!(
            first.to_lowercase().as_str(),
            "this" | "his" | "its" | "was" | "is"
        );
    plain.then(|| format!("{stem}'s {rest}"))
}

/// A title ending in a number after its franchise's name: (`Pines of the North`, 3) for
/// `Pines of the North 3`. Only numbers 1 to 20 count.
pub(super) fn split_trailing_number(title: &str) -> Option<(&str, u32)> {
    let (name, number) = title.trim().rsplit_once(' ')?;
    let number: u32 = number.parse().ok()?;
    ((1..=20).contains(&number) && !name.trim().is_empty()).then_some((name.trim(), number))
}

/// A sequel number must introduce the subtitle, either alone or following
/// a part label. A number later in the subtitle can name anything.
pub(crate) fn sequel_number(rest: &str) -> Option<u32> {
    const ROMAN: [&str; 21] = [
        "", "i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii", "xiii",
        "xiv", "xv", "xvi", "xvii", "xviii", "xix", "xx",
    ];
    let mut words = rest.split_whitespace();
    let label = match words.next()? {
        "part" | "pt" | "chapter" | "episode" | "volume" | "vol" => words.next()?,
        first => first,
    };
    label.parse().ok().or_else(|| {
        ROMAN
            .iter()
            .position(|word| *word == label)
            .map(|n| n as u32)
    })
}

/// A possible feature in a numbered franchise. Keep uncertain entries in
/// place so they cannot silently promote a later film.
#[derive(Debug, Clone)]
pub(super) struct FranchiseFilm {
    pub(super) imdb_id: String,
    pub(super) year: Option<u32>,
    pub(super) released: Option<String>,
    pub(super) feature: bool,
    pub(super) number: Option<u32>,
}
