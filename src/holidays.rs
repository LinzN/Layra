//! Public holidays in Germany. They are no working days for the deadlines Layra counts.

use chrono::{Datelike, Duration, NaiveDate, Weekday};

#[derive(Clone, Copy)]
enum Holiday {
    /// Month and day.
    Date(u32, u32),
    /// Days after Easter Sunday.
    Easter(i64),
    /// Buß- und Bettag, the Wednesday before November 23.
    Repentance,
}
use Holiday::*;

const EVERYWHERE: &[Holiday] = &[Date(1, 1), Easter(-2), Easter(1), Date(5, 1), Easter(39), Easter(50), Date(10, 3), Date(12, 25), Date(12, 26)];

const EPIPHANY: Holiday = Date(1, 6);
const WOMENS_DAY: Holiday = Date(3, 8);
const CORPUS_CHRISTI: Holiday = Easter(60);
const ASSUMPTION: Holiday = Date(8, 15);
const CHILDRENS_DAY: Holiday = Date(9, 20);
const REFORMATION: Holiday = Date(10, 31);
const ALL_SAINTS: Holiday = Date(11, 1);

/// What a state has beside the nationwide ones, None for an unknown state. Left out: holidays of
/// single communities (Assumption in Bavaria) and those that are always on a Sunday.
fn of_state(state: &str) -> Option<&'static [Holiday]> {
    Some(match state {
        "" => &[],
        "BW" | "BY" => &[EPIPHANY, CORPUS_CHRISTI, ALL_SAINTS],
        "BE" => &[WOMENS_DAY],
        "BB" | "HB" | "HH" | "NI" | "SH" => &[REFORMATION],
        "HE" => &[CORPUS_CHRISTI],
        "MV" => &[WOMENS_DAY, REFORMATION],
        "NW" | "RP" => &[CORPUS_CHRISTI, ALL_SAINTS],
        "SL" => &[CORPUS_CHRISTI, ASSUMPTION, ALL_SAINTS],
        "SN" => &[REFORMATION, Repentance],
        "ST" => &[EPIPHANY, REFORMATION],
        "TH" => &[CHILDRENS_DAY, REFORMATION],
        _ => return None,
    })
}

pub fn known(state: &str) -> bool {
    of_state(state).is_some()
}

/// Easter Sunday (Gregorian calendar).
fn easter(year: i32) -> Option<NaiveDate> {
    let (a, b, c) = (year % 19, year / 100, year % 100);
    let h = (19 * a + b - b / 4 - (b - (b + 8) / 25 + 1) / 3 + 15) % 30;
    let l = (32 + 2 * (b % 4) + 2 * (c / 4) - h - c % 4) % 7;
    let day = h + l - 7 * ((a + 11 * h + 22 * l) / 451) + 114;
    NaiveDate::from_ymd_opt(year, (day / 31) as u32, (day % 31 + 1) as u32)
}

impl Holiday {
    fn is(self, d: NaiveDate) -> bool {
        match self {
            Date(month, day) => (d.month(), d.day()) == (month, day),
            Easter(days) => easter(d.year()).is_some_and(|e| e + Duration::days(days) == d),
            Repentance => d.month() == 11 && (16..23).contains(&d.day()) && d.weekday() == Weekday::Wed,
        }
    }
}

/// The day `n` working days later: Monday to Saturday without the holidays of the state
/// (key like "SL", empty = only the nationwide ones).
pub fn add_workdays(from: NaiveDate, n: u32, state: &str) -> NaiveDate {
    let free = |d: NaiveDate| d.weekday() == Weekday::Sun || EVERYWHERE.iter().chain(of_state(state).unwrap_or_default()).any(|h| h.is(d));
    let mut d = from;
    for _ in 0..n.min(60) {
        d += Duration::days(1);
        while free(d) {
            d += Duration::days(1);
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn holidays(year: i32, state: &str) -> String {
        let days = NaiveDate::from_ymd_opt(year, 1, 1).unwrap().iter_days().take_while(|x| x.year() == year);
        let all: Vec<&Holiday> = EVERYWHERE.iter().chain(of_state(state).unwrap()).collect();
        days.filter(|x| all.iter().any(|h| h.is(*x))).map(|x| x.format("%d.%m.").to_string()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn holidays_of_a_year() {
        assert_eq!(holidays(2027, "SL"), "01.01. 26.03. 29.03. 01.05. 06.05. 17.05. 27.05. 15.08. 03.10. 01.11. 25.12. 26.12.");
        assert_eq!(holidays(2027, "SN"), "01.01. 26.03. 29.03. 01.05. 06.05. 17.05. 03.10. 31.10. 17.11. 25.12. 26.12.");
        assert_eq!(holidays(2028, ""), "01.01. 14.04. 17.04. 01.05. 25.05. 05.06. 03.10. 25.12. 26.12.");
        assert!(known("BY") && known("") && !known("XX"));
        for (year, day) in [(2024, "2024-03-31"), (2025, "2025-04-20"), (2026, "2026-04-05"), (2038, "2038-04-25"), (2049, "2049-04-18"), (2076, "2076-04-19")] {
            assert_eq!(easter(year), Some(d(day)));
        }
    }

    #[test]
    fn working_days() {
        let add = |from: &str, n, state| add_workdays(d(from), n, state).to_string();
        assert_eq!(add("2027-01-08", 1, "SL"), "2027-01-09", "Saturday counts");
        assert_eq!(add("2027-01-09", 1, "SL"), "2027-01-11", "Sunday does not");
        assert_eq!(add("2026-12-23", 3, "SL"), "2026-12-29", "Christmas");
        assert_eq!(add("2026-12-31", 1, "SL"), "2027-01-02");
        assert_eq!(add("2027-05-26", 1, "SL"), "2027-05-28", "Fronleichnam");
        assert_eq!(add("2027-05-26", 1, "BE"), "2027-05-27");
        assert_eq!(add("2027-03-25", 2, ""), "2027-03-30", "Easter");
        assert_eq!(add("2027-03-28", 0, "SL"), "2027-03-28");
    }
}
