//! The day an episode aired. A daily show's files are named by it and not by a number:
//! `The.Daily.Show.2024.03.15.Guest.mkv`. Until a service says which episode that was, the day
//! itself is the episode's number: 20240315.
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct AirDate {
    year: u32,
    month: u32,
    day: u32,
}

impl AirDate {
    /// A day of the calendar in the age of television.
    pub(crate) fn new(year: u32, month: u32, day: u32) -> Option<Self> {
        ((1930..=2099).contains(&year)
            && (1..=12).contains(&month)
            && (1..=last_day(year, month)).contains(&day))
        .then_some(Self { year, month, day })
    }

    /// The day a number stands for. Real episode numbers have five digits at most.
    pub(crate) fn from_number(number: u32) -> Option<Self> {
        Self::new(number / 10_000, number / 100 % 100, number % 100)
    }

    pub(crate) fn number(self) -> u32 {
        self.year * 10_000 + self.month * 100 + self.day
    }

    /// A service's `2024-03-15`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('-').map(|part| {
            part.bytes()
                .all(|c| c.is_ascii_digit())
                .then(|| part.parse().ok())
                .flatten()
        });
        let date = Self::new(parts.next()??, parts.next()??, parts.next()??)?;
        parts.next().is_none().then_some(date)
    }
}

impl fmt::Display for AirDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

pub(crate) fn leap_year(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// The last day of a month (1 to 12).
pub(crate) fn last_day(year: u32, month: u32) -> u32 {
    match month {
        2 if leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_and_its_number_stand_for_each_other() {
        for (number, text) in [
            (20240315, "2024-03-15"),
            (20240229, "2024-02-29"),
            (19991231, "1999-12-31"),
        ] {
            let date = AirDate::from_number(number).unwrap();
            assert_eq!(date.to_string(), text);
            assert_eq!(date.number(), number);
            assert_eq!(AirDate::parse(text), Some(date));
            assert_eq!(AirDate::parse(&format!(" {text} ")), Some(date));
        }
        for number in [
            0, 5, 2024, 10986, 99999, 20240230, 20230229, 20241301, 20240300, 18990101,
        ] {
            assert_eq!(AirDate::from_number(number), None, "{number}");
        }
        for text in [
            "",
            "0000-00-00",
            "2024-03",
            "2024-03-15-1",
            "2024-3x-15",
            "15-03-2024",
        ] {
            assert_eq!(AirDate::parse(text), None, "{text}");
        }
    }
}
