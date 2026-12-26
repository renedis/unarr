//! `DateTime.Parse` of .NET 8 in the invariant culture, after
//! `System.Globalization.DateTimeParse`: a text is read as tokens, a table
//! says what each token makes of what came before, and a complete date or
//! time is taken as soon as there is one. It is what the originals read the
//! dates of a feed with, so what it takes and refuses matters as much as
//! what it reads: "10 Jan" is January 2010, and a wrong weekday no date.
//!
//! Sonarr runs on .NET 6, where the years 30 to 49 are in the last century
//! and a second has no fraction behind a comma; no release has such a date.
//!
//! Left out: the Chinese, Japanese and Korean suffixes of a number, and a
//! date between two `#`.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};

/// The date and time a text gives, and its offset from UTC in seconds when
/// it has one. `now` is the wall clock a missing year or date is taken from.
pub fn parse(text: &str, now: NaiveDateTime) -> Option<(NaiveDateTime, Option<i32>)> {
    let mut parser = Parser {
        text: text.chars().collect(),
        at: 0,
        numbers: Vec::new(),
        year: None,
        month: None,
        weekday: None,
        afternoon: None,
        fraction: 0.0,
        offset: None,
        date: None,
        time: None,
        now,
    };
    parser.run()
}

/// The instant a text gives, one without an offset being in UTC
/// (`DateTimeStyles.AssumeUniversal`).
pub fn parse_utc(text: &str) -> Option<DateTime<Utc>> {
    let (value, offset) = parse(text, chrono::Local::now().naive_local())?;
    let utc = value.checked_sub_signed(Duration::seconds(offset.unwrap_or(0).into()))?;
    (1..=9999).contains(&utc.year()).then(|| utc.and_utc())
}

/// The same, one without an offset being the time here
/// (`DateTime.Parse(text).ToUniversalTime()`).
pub fn parse_local(text: &str) -> Option<DateTime<Utc>> {
    let (value, offset) = parse(text, chrono::Local::now().naive_local())?;
    let utc = match offset {
        Some(offset) => value.checked_sub_signed(Duration::seconds(offset.into()))?,
        None => value.and_local_timezone(chrono::Local).earliest()?.naive_utc(),
    };
    (1..=9999).contains(&utc.year()).then(|| utc.and_utc())
}

/// What a token is, with what follows it (`DTT`).
#[derive(Clone, Copy, PartialEq)]
enum Token {
    End,
    NumberEnd,
    NumberMark,
    NumberSpace,
    NumberDate,
    NumberTime,
    MonthEnd,
    MonthSpace,
    MonthDate,
    Weekday,
    YearSpace,
    YearDate,
    YearEnd,
    Zone,
}

/// What was read so far (`DS`): `N` a number, `M` a month's name, `Y` a
/// year, `d` a date separator and `t` a time separator behind it. The ones
/// from `DxNn` on are complete dates (`Dx`) and times (`Tx`).
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum State {
    Begin,
    N,
    Nn,
    Nd,
    DNn,
    Nnd,
    M,
    Mn,
    Nm,
    Mnd,
    Y,
    Yn,
    Ynd,
    Ym,
    Ymd,
    Nt,
    Nnt,
    Error,
    DxNn,
    DxNnn,
    DxMn,
    DxNm,
    DxMnn,
    DxYnn,
    DxNny,
    DxYmn,
    DxYn,
    DxYm,
    TxN,
    TxNn,
    TxNnn,
}

/// `s_dateParsingStates`: a row for each incomplete state, a column for each
/// token.
#[rustfmt::skip]
const STATES: [[State; 14]; 17] = {
    use State::{Begin, DNn, DxMn, DxMnn, DxNm, DxNn, DxNnn, DxNny, DxYm, DxYmn, DxYn, DxYnn, Error as X, Mn, Mnd,
        Nd, Nm, Nn, Nnd, Nnt, Nt, TxN, TxNn, TxNnn, Ym, Ymd, Yn, Ynd, M, N, Y};
    [
        // End, NumberEnd, NumberMark, NumberSpace, NumberDate, NumberTime, MonthEnd, MonthSpace, MonthDate, Weekday, YearSpace, YearDate, YearEnd, Zone
        /* Begin */ [Begin, X, TxN, N, Nd, Nt, X, M, M, Begin, Y, Y, X, Begin],
        /* N */ [X, DxNn, TxNn, Nn, Nnd, X, DxNm, Nm, Mnd, N, Yn, Ynd, DxYn, N],
        /* Nn */ [DxNn, DxNnn, TxNnn, DxNnn, X, Nt, DxMnn, DxMnn, X, Nn, DxNny, X, DxNny, Nn],
        /* Nd */ [X, DxNn, X, DNn, Nnd, X, DxNm, Mn, Mnd, Nd, Yn, Ynd, DxYn, X],
        /* DNn */ [DxNn, DxNnn, TxN, DxNnn, X, Nt, DxMnn, DxMnn, X, DNn, DxNny, X, DxNny, X],
        /* Nnd */ [X, DxNnn, DxNnn, DxNnn, X, X, DxMnn, DxMnn, X, Nnd, DxNny, X, DxNny, X],
        /* M */ [X, DxMn, X, Mn, Mnd, X, X, X, X, M, Ym, Ymd, DxYm, X],
        /* Mn */ [DxMn, DxMnn, DxMnn, DxMnn, X, Nt, X, X, X, Mn, DxYmn, X, DxYmn, X],
        /* Nm */ [DxNm, DxMnn, DxMnn, DxMnn, X, Nt, X, X, X, Nm, DxYmn, X, DxYmn, X],
        /* Mnd */ [X, DxMnn, X, DxMnn, X, X, X, X, X, Mnd, DxYmn, X, DxYmn, X],
        /* Y */ [X, DxYn, X, Yn, Ynd, X, DxYm, Ym, Ymd, Y, X, X, X, X],
        /* Yn */ [DxYn, DxYnn, DxYnn, DxYnn, X, X, DxYmn, DxYmn, X, Yn, X, X, X, X],
        /* Ynd */ [X, DxYnn, DxYnn, DxYnn, X, X, DxYmn, DxYmn, X, Yn, X, X, X, X],
        /* Ym */ [DxYm, DxYmn, DxYmn, DxYmn, X, X, X, X, X, Ym, X, X, X, X],
        /* Ymd */ [X, DxYmn, DxYmn, DxYmn, X, X, X, X, X, Ym, X, X, X, X],
        /* Nt */ [X, TxNn, TxNn, TxNn, X, Nnt, DxNm, Nm, X, X, X, X, X, Nt],
        /* Nnt */ [X, TxNnn, TxNnn, TxNnn, X, X, X, X, X, Nnt, X, X, X, Nnt],
    ]
};

fn next_state(state: State, token: Token) -> State {
    STATES[state as usize][token as usize]
}

/// What stands behind a number or a month (`GetSeparatorToken`).
enum Separator {
    End,
    Space,
    Date,
    Time,
    /// `-`, which may also begin an offset: where to go back to then.
    DateOrOffset(usize),
    Mark(bool),
    /// The `T` between a date and a time.
    LocalTime,
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const WEEKDAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

struct Parser {
    text: Vec<char>,
    at: usize,
    /// The numbers that are no date or time yet, three at most.
    numbers: Vec<i32>,
    year: Option<i32>,
    month: Option<i32>,
    weekday: Option<u32>,
    afternoon: Option<bool>,
    fraction: f64,
    offset: Option<i32>,
    date: Option<NaiveDate>,
    time: Option<(i32, i32, i32)>,
    now: NaiveDateTime,
}

impl Parser {
    fn run(&mut self) -> Option<(NaiveDateTime, Option<i32>)> {
        let mut state = State::Begin;
        let mut complete = false;
        loop {
            let Some((token, separator)) = self.token(state)? else {
                continue;
            };
            if matches!(separator, Some(Separator::LocalTime)) {
                // "2025-01-10T": what is left has to be the time.
                if !matches!(state, State::Ynd | State::Yn) {
                    return None;
                }
                self.date = Some(day(self.year?, self.numbers[0], self.numbers[1])?);
                self.iso_time()?;
                break;
            }
            state = next_state(state, token);
            if state == State::Error {
                return None;
            }
            if state > State::Error {
                self.take(state)?;
                complete = true;
                state = State::Begin;
            }
            if matches!(token, Token::End | Token::NumberEnd | Token::MonthEnd) {
                if !complete {
                    return None;
                }
                break;
            }
        }
        let date = self.date.unwrap_or(self.now.date());
        let (hour, minute, second) = self.time.unwrap_or_default();
        let hour = match self.afternoon {
            Some(false) if !(0..=12).contains(&hour) => return None,
            Some(true) if !(0..=23).contains(&hour) => return None,
            Some(false) if hour == 12 => 0,
            Some(true) if hour < 12 => hour + 12,
            _ => hour,
        };
        let time = date.and_hms_opt(hour as u32, minute as u32, second as u32)?;
        let ticks = (self.fraction * 1e7).round_ties_even() as i64;
        let time = time.checked_add_signed(Duration::nanoseconds(ticks * 100))?;
        let weekday = time.weekday().num_days_from_sunday();
        let right = self.weekday.is_none_or(|w| w == weekday) && time.year() <= 9999;
        let offset_allowed = self.offset.is_none_or(|o| o.abs() <= 14 * 3600);
        (right && offset_allowed).then_some((time, self.offset))
    }

    /// `Lex`: the next token. `Some(None)` is one that says nothing by
    /// itself (a comma, AM), `None` one that makes the text no date.
    #[allow(clippy::type_complexity)]
    fn token(&mut self, state: State) -> Option<Option<(Token, Option<Separator>)>> {
        self.skip_space();
        let Some(&c) = self.text.get(self.at) else {
            return Some(Some((Token::End, None)));
        };
        if c.is_ascii_digit() {
            return self.number(state).map(Some);
        }
        if matches!(c, ',' | '.') {
            self.at += 1;
            return Some(None);
        }
        if let Some(month) = self.name(&MONTHS) {
            if self.month.is_some() {
                return None;
            }
            let token = match self.separator() {
                Separator::End => Token::MonthEnd,
                Separator::Space => Token::MonthSpace,
                Separator::Date => Token::MonthDate,
                Separator::DateOrOffset(back) => {
                    self.date_or_space(state, back, Token::MonthDate, Token::MonthSpace)
                }
                _ => return None,
            };
            self.month = Some(month as i32 + 1);
            return Some(Some((token, None)));
        }
        if let Some(weekday) = self.name(&WEEKDAYS) {
            let first = self.weekday.replace(weekday as u32).is_none();
            return first.then_some(Some((Token::Weekday, None)));
        }
        if self.word("gmt") || self.word("z") {
            let first = self.offset.replace(0).is_none();
            return first.then_some(Some((Token::Zone, None)));
        }
        if let Some(afternoon) = self.mark() {
            return self.afternoon.replace(afternoon).is_none().then_some(None);
        }
        if self.word("a.d.") || self.word("ad") {
            return Some(None);
        }
        if matches!(c, '+' | '-') && self.offset.is_none() {
            self.offset = Some(self.zone()?);
            return Some(None);
        }
        None
    }

    fn number(&mut self, state: State) -> Option<(Token, Option<Separator>)> {
        let (value, digits) = self.digits();
        if self.numbers.len() == 3 || digits > 8 {
            return None;
        }
        if state == State::Nnt
            && matches!(self.text.get(self.at), Some('.' | ','))
            && self.at + 1 < self.text.len()
        {
            self.fraction = self.fraction();
        }
        let in_time = matches!(state, State::Nt | State::Nnt);
        if in_time {
            self.zone_behind()?;
        }
        if digits > 2 {
            if self.year.replace(value).is_some() {
                return None;
            }
            let token = match self.separator() {
                Separator::End => Token::YearEnd,
                Separator::Space => Token::YearSpace,
                Separator::Date => Token::YearDate,
                Separator::Mark(afternoon) => {
                    if self.afternoon.replace(afternoon).is_some() {
                        return None;
                    }
                    Token::YearSpace
                }
                Separator::DateOrOffset(back) => {
                    self.date_or_space(state, back, Token::YearDate, Token::YearSpace)
                }
                Separator::Time | Separator::LocalTime => return None,
            };
            return Some((token, None));
        }
        let separator = self.separator();
        let token = match separator {
            Separator::End => Token::NumberEnd,
            Separator::Space => Token::NumberSpace,
            Separator::Date => Token::NumberDate,
            Separator::Time => Token::NumberTime,
            Separator::DateOrOffset(back) => {
                self.date_or_space(state, back, Token::NumberDate, Token::NumberSpace)
            }
            Separator::Mark(afternoon) => {
                if self.afternoon.replace(afternoon).is_some() {
                    return None;
                }
                if state == State::DNn {
                    // "1/10 3 PM": the date is complete, the number a time.
                    self.take(State::DxNn)?;
                }
                if in_time {
                    self.numbers.push(value);
                    self.zone_behind()?;
                    return Some((Token::NumberMark, None));
                }
                Token::NumberMark
            }
            Separator::LocalTime => Token::NumberSpace,
        };
        self.numbers.push(value);
        Some((token, Some(separator)))
    }

    /// Whether the `-` behind a number separates a date or begins an offset.
    fn date_or_space(&mut self, state: State, back: usize, date: Token, space: Token) -> Token {
        if next_state(state, date) == State::Error && next_state(state, space) > State::Error {
            self.at = back;
            space
        } else {
            date
        }
    }

    /// `ProcessTerminalState`: a date or a time out of what was read. A
    /// number of two digits is a month before it is a day, and "10 Jan" a
    /// year and a month.
    fn take(&mut self, state: State) -> Option<()> {
        let numbers = std::mem::take(&mut self.numbers);
        let n = |i: usize| numbers.get(i).copied();
        if state >= State::TxN {
            let time = match state {
                State::TxN if self.afternoon.is_some() => (n(0)?, 0, 0),
                State::TxN => return None,
                State::TxNn => (n(0)?, n(1)?, 0),
                _ => (n(0)?, n(1)?, n(2)?),
            };
            return self.time.replace(time).is_none().then_some(());
        }
        let this_year = self.now.year();
        let date = match state {
            State::DxNn => day(this_year, n(0)?, n(1)?),
            State::DxNnn => day(four_digits(n(2)?), n(0)?, n(1)?),
            State::DxMn => day(this_year, self.month?, n(0)?),
            State::DxNm => day(four_digits(n(0)?), self.month?, 1),
            State::DxMnn => {
                let (month, n1, n2) = (self.month?, n(0)?, n(1)?);
                day(four_digits(n2), month, n1).or_else(|| day(four_digits(n1), month, n2))
            }
            State::DxYnn | State::DxNny => day(self.year?, n(0)?, n(1)?),
            State::DxYmn => day(self.year?, self.month?, n(0)?),
            State::DxYn => day(self.year?, n(0)?, 1),
            _ => day(self.year?, self.month?, 1),
        }?;
        self.date.replace(date).is_none().then_some(())
    }

    /// `ParseISO8601` behind the `T`: two digits each.
    fn iso_time(&mut self) -> Option<()> {
        let hour = self.two_digits()?;
        self.colon().then_some(())?;
        let minute = self.two_digits()?;
        let mut second = 0;
        if self.colon() {
            second = self.two_digits()?;
            if matches!(self.text.get(self.at), Some('.' | ',')) {
                let from = self.at;
                self.fraction = self.fraction();
                (self.at > from + 1).then_some(())?;
            }
        }
        self.time = Some((hour, minute, second));
        self.skip_space();
        match self.text.get(self.at) {
            Some('+' | '-') => self.offset = Some(self.zone()?),
            Some('Z' | 'z') => {
                self.at += 1;
                self.offset = Some(0);
            }
            _ => {}
        }
        self.skip_space();
        (self.at == self.text.len()).then_some(())
    }

    fn two_digits(&mut self) -> Option<i32> {
        self.skip_space();
        let from = self.at;
        let two = self.text.get(from..from + 2)?;
        self.at += 2;
        let two: String = two.iter().filter(|c| c.is_ascii_digit()).collect();
        (two.len() == 2).then(|| two.parse().ok()).flatten()
    }

    fn colon(&mut self) -> bool {
        let from = self.at;
        self.skip_space();
        let found = self.text.get(self.at) == Some(&':');
        self.at = if found { self.at + 1 } else { from };
        found
    }

    fn skip_space(&mut self) {
        while self.text.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
    }

    fn digits(&mut self) -> (i32, usize) {
        let from = self.at;
        let mut value = 0i32;
        while let Some(digit) = self.text.get(self.at).and_then(|c| c.to_digit(10)) {
            value = value.wrapping_mul(10).wrapping_add(digit as i32);
            self.at += 1;
        }
        (value, self.at - from)
    }

    /// The digits behind the point `at` is on.
    fn fraction(&mut self) -> f64 {
        let (mut value, mut base) = (0.0, 0.1);
        self.at += 1;
        while let Some(digit) = self.text.get(self.at).and_then(|c| c.to_digit(10)) {
            value += f64::from(digit) * base;
            base *= 0.1;
            self.at += 1;
        }
        value
    }

    /// `HandleTimeZone`: an offset right behind a time.
    fn zone_behind(&mut self) -> Option<()> {
        let from = self.at;
        self.skip_space();
        if !matches!(self.text.get(self.at), Some('+' | '-')) || self.at + 1 >= self.text.len() {
            self.at = from;
            return Some(());
        }
        let zone = self.zone()?;
        self.offset.replace(zone).is_none().then_some(())
    }

    /// `ParseTimeZone`: "+8", "+08", "+0800" or "+08:00", in seconds.
    fn zone(&mut self) -> Option<i32> {
        let sign = if self.text[self.at] == '-' { -1 } else { 1 };
        self.at += 1;
        let (value, digits) = self.digits();
        let (hours, minutes) = match digits {
            1 | 2 if self.text.get(self.at) == Some(&':') => {
                self.at += 1;
                let (minutes, digits) = self.digits();
                (1..=2).contains(&digits).then_some((value, minutes))?
            }
            1 | 2 => (value, 0),
            3 | 4 => (value / 100, value % 100),
            _ => return None,
        };
        (minutes < 60).then_some(sign * (hours * 3600 + minutes * 60))
    }

    fn separator(&mut self) -> Separator {
        let back = self.at;
        self.skip_space();
        let Some(&c) = self.text.get(self.at) else {
            return Separator::End;
        };
        if let Some(afternoon) = self.mark() {
            return Separator::Mark(afternoon);
        }
        if self.word("t") {
            return Separator::LocalTime;
        }
        let separator = match c {
            '/' => Separator::Date,
            ':' => Separator::Time,
            '-' => Separator::DateOrOffset(back),
            _ => return Separator::Space,
        };
        self.at += 1;
        separator
    }

    fn mark(&mut self) -> Option<bool> {
        if self.word("am") {
            Some(false)
        } else {
            self.word("pm").then_some(true)
        }
    }

    /// The word at `at`, which another letter may not follow.
    fn word(&mut self, word: &str) -> bool {
        let end = self.at + word.len();
        let found = self.text.get(self.at..end).is_some_and(|t| {
            t.iter()
                .zip(word.chars())
                .all(|(a, b)| a.eq_ignore_ascii_case(&b))
        }) && !self.text.get(end).is_some_and(|c| c.is_alphabetic());
        if found {
            self.at = end;
        }
        found
    }

    /// Which of `names` stands at `at`, in full or as its first three letters.
    fn name(&mut self, names: &[&str]) -> Option<usize> {
        (0..names.len()).find(|&i| self.word(names[i]) || self.word(&names[i][..3]))
    }
}

/// `Calendar.ToFourDigitYear` up to 2049.
fn four_digits(year: i32) -> i32 {
    match year {
        0..=49 => year + 2000,
        50..=99 => year + 1900,
        _ => year,
    }
}

fn day(year: i32, month: i32, day: i32) -> Option<NaiveDate> {
    (1..=9999).contains(&year).then_some(())?;
    NaiveDate::from_ymd_opt(year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Option<String> {
        let now = NaiveDate::from_ymd_opt(2026, 12, 25)?.and_hms_opt(6, 0, 0)?;
        parse(text, now).map(|(time, offset)| format!("{time} {offset:?}"))
    }

    /// The dates of a feed's items and what Radarr 7.1.2.11103 made of them.
    #[test]
    fn the_dates_of_a_feed_are_the_originals() {
        for line in include_str!("net_date_samples.txt").lines() {
            let (text, original) = line.rsplit_once('|').expect("a date and its answer");
            let read = crate::indexers::rss::parse_date(text).map(crate::time::format_utc);
            assert_eq!(read.as_deref().unwrap_or(""), original, "{text}");
        }
    }

    #[test]
    fn what_is_missing_is_taken_from_today() {
        assert_eq!(at("03:12").as_deref(), Some("2026-12-25 03:12:00 None"));
        assert_eq!(at("3 PM GMT").as_deref(), Some("2026-12-25 15:00:00 Some(0)"));
        assert_eq!(at("Jan 10").as_deref(), Some("2026-01-10 00:00:00 None"));
        assert_eq!(at("10/1").as_deref(), Some("2026-10-01 00:00:00 None"));
    }

    #[test]
    fn a_text_that_is_no_date_is_refused() {
        for text in [
            "",
            " ",
            ":",
            "+",
            "-",
            "T",
            "1:",
            "1:2:",
            "2025-",
            "2025-1-1T",
            "2025-1-1T1",
            "2025-1-1T01:0",
            "€",
            "1/2 é",
        ] {
            assert_eq!(at(text), None, "{text}");
        }
    }
}
