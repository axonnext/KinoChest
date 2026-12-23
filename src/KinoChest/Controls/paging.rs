//! Fit cover titles and information pages to their available space. Slint measures
//! with the active renderer, so the breaks follow the user's font and scaling.
use slint::SharedString;

/// Keep an overwide word on its own line. The renderer can elide it
/// without sending the rest of the word to the beginning of the next line.
pub(crate) fn cover_lines(
    title: &str,
    capacity: usize,
    mut fits: impl FnMut(&str) -> bool,
) -> Vec<SharedString> {
    let mut rows = Vec::new();
    if capacity == 0 {
        return rows;
    }
    let mut line = String::new();
    for word in title.split_whitespace() {
        if line.is_empty() {
            line.push_str(word);
            continue;
        }
        let end = line.len();
        line.push(' ');
        line.push_str(word);
        if fits(&line) {
            continue;
        }
        line.truncate(end);
        if rows.len() + 1 == capacity {
            line.push('…');
            break;
        }
        rows.push(line.as_str().into());
        line.clear();
        line.push_str(word);
    }
    if !line.is_empty() {
        rows.push(line.as_str().into());
    }
    rows
}

/// Measure only a growing prefix of the remaining text. Probing the entire
/// remainder on every page would repeatedly shape the end of a long synopsis.
fn fitting_end(text: &str, fits: &mut impl FnMut(&str) -> bool) -> usize {
    let mut low = 0;
    let mut high = text.len().min(128);
    while fits(&text[..text.floor_char_boundary(high)]) {
        if high == text.len() {
            return high;
        }
        low = high;
        high = high.saturating_mul(2).min(text.len());
    }
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if fits(&text[..text.floor_char_boundary(mid)]) {
            low = mid;
        } else {
            high = mid;
        }
    }
    // Even if the viewport is briefly smaller than a glyph, always make
    // progress and never cut a UTF-8 sequence.
    text.floor_char_boundary(low)
        .max(text.ceil_char_boundary(1))
}

pub(crate) fn split(mut text: &str, mut fits: impl FnMut(&str) -> bool) -> Vec<&str> {
    let mut pages = Vec::new();
    text = text.trim();
    while !text.is_empty() {
        let end = fitting_end(text, &mut fits);
        let mut page = &text[..end];
        // Prefer a whole word. Only split a word if it cannot fit by itself.
        if end < text.len()
            && !text[end..].starts_with(char::is_whitespace)
            && let Some(space) = page.rfind(char::is_whitespace)
        {
            page = &page[..space];
        }
        pages.push(page.trim_end());
        text = text[page.len()..].trim_start();
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(title: &str, width: usize, capacity: usize) -> Vec<String> {
        cover_lines(title, capacity, |s| s.chars().count() <= width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn cover_reflows_at_word_boundaries_and_recovers_after_resizing() {
        let title = "Northern Sky (2023)";
        assert_eq!(rows(title, 8, 5), ["Northern", "Sky", "(2023)"]);
        assert_eq!(rows(title, 12, 5), ["Northern Sky", "(2023)"]);
        assert_eq!(rows(title, 19, 5), [title]);
        assert_eq!(rows(title, 7, 5), ["Northern", "Sky", "(2023)"]);
    }

    #[test]
    fn wide_words_stay_on_one_row_and_leave_the_following_title_intact() {
        assert_eq!(
            rows("  L’été  à  Montréal  ", 5, 4),
            ["L’été", "à", "Montréal"]
        );
        assert_eq!(
            rows("WALL·E The Incredibles", 6, 4),
            ["WALL·E", "The", "Incredibles"]
        );
        assert_eq!(
            rows("A Very-Long-Word Again", 6, 3),
            ["A", "Very-Long-Word", "Again"]
        );
        assert_eq!(rows("東京物語 (1953)", 3, 2), ["東京物語", "(1953)"]);
    }

    #[test]
    fn limited_cover_space_marks_omitted_words_and_stops_measuring() {
        assert!(rows("Title", 20, 0).is_empty());
        assert!(rows("  ", 20, 1).is_empty());
        assert_eq!(rows("One Two Three Four", 7, 1), ["One Two…"]);
        assert_eq!(rows("One Two Three Four", 7, 2), ["One Two", "Three…"]);
        let mut count = 0;
        let title = "Word ".repeat(10_000);
        let output = cover_lines(&title, 2, |_| {
            count += 1;
            false
        });
        assert_eq!(count, 2);
        assert_eq!(output[1].as_str(), "Word…");
    }

    #[test]
    fn keeps_words_and_paragraph_breaks_that_fit() {
        let plot = "One.\n\nTwo. Three more words.";
        let pages = split(plot, |part| part.len() <= 13);
        assert_eq!(pages, ["One.\n\nTwo.", "Three more", "words."]);
        assert_eq!(split(plot, |_| true), [plot]);
        assert!(split("  \n ", |_| true).is_empty());
    }

    #[test]
    fn uses_measured_width_instead_of_a_character_limit() {
        let pages = split("WWW iii iii WW", |s| {
            s.chars()
                .map(|ch| if ch == 'W' { 3 } else { 1 })
                .sum::<usize>()
                <= 9
        });
        assert_eq!(pages, ["WWW", "iii iii", "WW"]);
    }

    #[test]
    fn overlong_tokens_preserve_every_character_even_during_a_resize() {
        let word = "Été🚂東京";
        let pages = split(word, |part| part.chars().count() <= 2);
        assert_eq!(pages, ["Ét", "é🚂", "東京"]);
        assert_eq!(split(word, |_| false).concat(), word);
    }

    #[test]
    fn a_long_synopsis_only_measures_nearby_text_for_each_page() {
        let plot = "a long journey ".repeat(10_000);
        let mut measured = 0;
        let pages = split(&plot, |part| {
            measured += part.len();
            part.len() <= 220
        });
        assert_eq!(pages.join(" "), plot.trim());
        assert!(pages.iter().all(|s| s.len() <= 220));
        assert!(measured < plot.len() * 20);
    }
}
