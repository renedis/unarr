//! Dates as Prowlarr reads them: `DateTimeUtil` (time ago, fuzzy dates,
//! Go layouts, the RFC 1123 pattern the Cardigann engine writes dates
//! in), the part of `DateTimeRoutines` it uses, and the pieces of .NET's
//! own `DateTime` it rests on (`ParseExact`, custom formats, kinds).
//!
//! .NET reads the clock and the machine's time zone itself. Here the
//! caller passes `now`, in the machine's local offset, and the local zone
//! is taken from it: a fixed offset, so no daylight saving changes.

use super::parseutil;
use crate::net_date;
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use fancy_regex::Regex;
use std::fmt;
use std::sync::LazyLock;

/// `DateTimeUtil.Rfc1123ZPattern`, the format of every date the Cardigann
/// engine hands on.
pub const RFC1123Z_PATTERN: &str = "ddd, dd MMM yyyy HH':'mm':'ss z";

const TICKS_PER_SECOND: i64 = 10_000_000;
const TICKS_PER_MINUTE: i64 = 60 * TICKS_PER_SECOND;
const TICKS_PER_HOUR: i64 = 60 * TICKS_PER_MINUTE;
const TICKS_PER_DAY: i64 = 24 * TICKS_PER_HOUR;
/// `DateTime.MaxValue.Ticks`.
const MAX_TICKS: i64 = 3_155_378_975_999_999_999;
/// 1970-01-01 in ticks.
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

const INVALID_DATE_EXCEPTION: &str = "NzbDrone.Core.Parser.InvalidDateException";
const FORMAT_EXCEPTION: &str = "System.FormatException";
const OVERFLOW_EXCEPTION: &str = "System.OverflowException";
const OUT_OF_RANGE_EXCEPTION: &str = "System.ArgumentOutOfRangeException";

const DATE_ARITHMETIC: &str =
    "The added or subtracted value results in an un-representable DateTime. (Parameter 't')";

const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const ABBREVIATED_DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const ABBREVIATED_MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A .NET exception: its type and its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateError {
    /// The .NET type, e.g. `NzbDrone.Core.Parser.InvalidDateException`.
    pub exception: &'static str,
    pub message: String,
}

impl DateError {
    fn new(exception: &'static str, message: impl Into<String>) -> DateError {
        DateError {
            exception,
            message: message.into(),
        }
    }

    fn invalid_date(message: impl Into<String>) -> DateError {
        DateError::new(INVALID_DATE_EXCEPTION, message)
    }

    fn format(message: impl Into<String>) -> DateError {
        DateError::new(FORMAT_EXCEPTION, message)
    }

    /// Whether it is an `InvalidDateException`, the one the Cardigann
    /// `dateparse` filter catches (any other fails the row).
    pub fn is_invalid_date(&self) -> bool {
        self.exception == INVALID_DATE_EXCEPTION
    }
}

impl fmt::Display for DateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DateError {}

/// .NET's `DateTimeKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateTimeKind {
    Unspecified,
    Utc,
    Local,
}

/// A .NET `DateTime`: a wall-clock value in 100 ns ticks with its kind,
/// and the machine's local offset, which formats and conversions use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetDateTime {
    ticks: i64,
    kind: DateTimeKind,
    local_offset: FixedOffset,
}

impl NetDateTime {
    /// A value from its wall clock, `None` outside years 1 to 9999.
    /// Nanoseconds are cut to ticks.
    #[cfg(test)]
    pub fn from_naive(value: NaiveDateTime, kind: DateTimeKind, local_offset: FixedOffset) -> Option<Self> {
        NetDateTime::from_ticks(naive_to_ticks(value)?, kind, local_offset)
    }

    fn from_ticks(ticks: i64, kind: DateTimeKind, local_offset: FixedOffset) -> Option<Self> {
        (0..=MAX_TICKS).contains(&ticks).then_some(NetDateTime {
            ticks,
            kind,
            local_offset,
        })
    }

    /// `DateTime.Now` (kind `Local`) for the given `now`.
    pub fn now(now: DateTime<FixedOffset>) -> Self {
        let ticks = naive_to_ticks(now.naive_local()).unwrap_or(0);
        NetDateTime {
            ticks,
            kind: DateTimeKind::Local,
            local_offset: *now.offset(),
        }
    }

    /// `DateTime.UtcNow` (kind `Utc`) for the given `now`.
    pub fn utc_now(now: DateTime<FixedOffset>) -> Self {
        let ticks = naive_to_ticks(now.naive_utc()).unwrap_or(0);
        NetDateTime {
            ticks,
            kind: DateTimeKind::Utc,
            local_offset: *now.offset(),
        }
    }

    pub fn ticks(&self) -> i64 {
        self.ticks
    }

    pub fn kind(&self) -> DateTimeKind {
        self.kind
    }

    pub fn local_offset(&self) -> FixedOffset {
        self.local_offset
    }

    /// The wall-clock value.
    pub fn naive(&self) -> NaiveDateTime {
        ticks_to_naive(self.ticks)
    }

    fn offset_ticks(&self) -> i64 {
        i64::from(self.local_offset.local_minus_utc()) * TICKS_PER_SECOND
    }

    /// `DateTime.ToUniversalTime`: `Unspecified` counts as local.
    pub fn to_universal_time(&self) -> NetDateTime {
        let ticks = match self.kind {
            DateTimeKind::Utc => self.ticks,
            _ => (self.ticks - self.offset_ticks()).clamp(0, MAX_TICKS),
        };
        NetDateTime {
            ticks,
            kind: DateTimeKind::Utc,
            ..*self
        }
    }

    /// `DateTime.ToLocalTime`: `Unspecified` counts as UTC.
    pub fn to_local_time(&self) -> NetDateTime {
        let ticks = match self.kind {
            DateTimeKind::Local => self.ticks,
            _ => (self.ticks + self.offset_ticks()).clamp(0, MAX_TICKS),
        };
        NetDateTime {
            ticks,
            kind: DateTimeKind::Local,
            ..*self
        }
    }

    /// The instant, in the local offset (`Unspecified` counts as local).
    pub fn to_fixed(&self) -> DateTime<FixedOffset> {
        let utc = ticks_to_naive(self.to_universal_time().ticks);
        DateTime::from_naive_utc_and_offset(utc, self.local_offset)
    }

    /// `DateTime.DayOfWeek`, Sunday being 0.
    pub fn day_of_week(&self) -> u32 {
        ((self.ticks / TICKS_PER_DAY + 1) % 7) as u32
    }

    /// `DateTime.ToString(format, CultureInfo.InvariantCulture)`: the tests
    /// check the parser against .NET's own texts with it.
    #[cfg(test)]
    pub fn format(&self, format: &str) -> Result<String, DateError> {
        format_custom(self, format)
    }

    /// `ToString(DateTimeUtil.Rfc1123ZPattern, InvariantCulture)`, e.g.
    /// "Wed, 02 Dec 2026 20:53:41 +1". As in .NET (Core), `z` is the
    /// local offset in whole hours, and +0 for a `Utc` value.
    pub fn rfc1123z(&self) -> String {
        let offset = match self.kind {
            DateTimeKind::Utc => 0,
            _ => i64::from(self.local_offset.local_minus_utc()),
        };
        format!(
            "{} {}{}",
            ticks_to_naive(self.ticks).format("%a, %d %b %Y %H:%M:%S"),
            if offset >= 0 { '+' } else { '-' },
            offset.abs() / 3600
        )
    }
}

/// `dt.ToString(DateTimeUtil.Rfc1123ZPattern, CultureInfo.InvariantCulture)`.
pub fn rfc1123z(dt: &NetDateTime) -> String {
    dt.rfc1123z()
}

fn naive_to_ticks(n: NaiveDateTime) -> Option<i64> {
    let days = i64::from(chrono::Datelike::num_days_from_ce(&n.date())) - 1;
    let time = n.time();
    let ticks = days * TICKS_PER_DAY
        + i64::from(time.num_seconds_from_midnight()) * TICKS_PER_SECOND
        + i64::from(time.nanosecond() % 1_000_000_000) / 100;
    (0..=MAX_TICKS).contains(&ticks).then_some(ticks)
}

fn ticks_to_naive(ticks: i64) -> NaiveDateTime {
    let days = ticks.div_euclid(TICKS_PER_DAY);
    let rest = ticks.rem_euclid(TICKS_PER_DAY);
    let date = NaiveDate::from_num_days_from_ce_opt((days + 1) as i32).unwrap_or(NaiveDate::MIN);
    let time = NaiveTime::from_num_seconds_from_midnight_opt(
        (rest / TICKS_PER_SECOND) as u32,
        ((rest % TICKS_PER_SECOND) * 100) as u32,
    )
    .unwrap_or(NaiveTime::MIN);
    date.and_time(time)
}

fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// `new DateTime(year, month, day, hour, minute, second)` in ticks, `None`
/// where the constructor throws.
fn ticks_of(year: i32, month: i32, day: i32, hour: i32, minute: i32, second: i32) -> Option<i64> {
    let valid = (1..=9999).contains(&year)
        && (1..=12).contains(&month)
        && day >= 1
        && day <= days_in_month(year, month)
        && (0..24).contains(&hour)
        && (0..60).contains(&minute)
        && (0..60).contains(&second);
    if !valid {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(year, month as u32, day as u32)?;
    let days = i64::from(chrono::Datelike::num_days_from_ce(&date)) - 1;
    Some(
        days * TICKS_PER_DAY
            + i64::from(hour) * TICKS_PER_HOUR
            + i64::from(minute) * TICKS_PER_MINUTE
            + i64::from(second) * TICKS_PER_SECOND,
    )
}

/// Year, month and day of a tick count.
fn ymd(ticks: i64) -> (i32, i32, i32) {
    let d = ticks_to_naive(ticks).date();
    (
        chrono::Datelike::year(&d),
        chrono::Datelike::month(&d) as i32,
        chrono::Datelike::day(&d) as i32,
    )
}

// ---------------------------------------------------------------------------
// DateTimeUtil
// ---------------------------------------------------------------------------

static TIME_AGO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bago"));
static TODAY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\btoday(?:[\s,]+(?:at){0,1}\s*|[\s,]*|$)"));
static TOMORROW: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\btomorrow(?:[\s,]+(?:at){0,1}\s*|[\s,]*|$)"));
static YESTERDAY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\byesterday(?:[\s,]+(?:at){0,1}\s*|[\s,]*|$)"));
static DAYS_OF_WEEK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\s+at\s+"));
static MISSING_YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"^(\d{1,2}-\d{1,2})(\s|$)"));
// 1 Jan 10:30
static MISSING_YEAR2: LazyLock<Regex> = LazyLock::new(|| re(r"^(\d{1,2}\s+\w{3})\s+(\d{1,2}\:\d{1,2}.*)$"));
static TIME_AGO_PART: LazyLock<Regex> = LazyLock::new(|| re(r"\s*?([\d\.]+)\s*?([^\d\s\.]+)\s*?"));

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// The first match of `regex`, as `Regex.Match` gives it (a pattern too
/// costly to run counts as no match).
fn first<'t>(regex: &Regex, text: &'t str) -> Option<fancy_regex::Captures<'t, str>> {
    regex.captures(text).ok().flatten()
}

fn group<'t>(caps: &fancy_regex::Captures<'t, str>, name: &str) -> &'t str {
    caps.name(name).map_or("", |m| m.as_str())
}

/// `int.Parse` of digits a regex matched: .NET's `\d` also takes other
/// scripts' digits, which `int.Parse` refuses.
fn parse_int(s: &str) -> Result<i32, DateError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DateError::format(format!(
            "The input string '{s}' was not in a correct format."
        )));
    }
    s.parse().map_err(|_| {
        DateError::new(
            OVERFLOW_EXCEPTION,
            "Value was either too large or too small for an Int32.",
        )
    })
}

/// `DateTimeUtil.UnixTimestampToDateTime(long)`: local time (kind `Local`).
pub fn unix_timestamp_to_date_time(
    unix_time: i64,
    now: DateTime<FixedOffset>,
) -> Result<NetDateTime, DateError> {
    // `AddSeconds` goes through a double.
    let seconds = unix_time as f64;
    if seconds.abs() > (MAX_TICKS / TICKS_PER_SECOND) as f64 {
        return Err(DateError::new(
            OUT_OF_RANGE_EXCEPTION,
            "Value to add was out of range. (Parameter 'value')",
        ));
    }
    let ticks = UNIX_EPOCH_TICKS + (seconds.trunc() as i64) * TICKS_PER_SECOND;
    let utc = NetDateTime::from_ticks(ticks, DateTimeKind::Utc, *now.offset())
        .ok_or_else(|| DateError::new(OUT_OF_RANGE_EXCEPTION, DATE_ARITHMETIC))?;
    Ok(utc.to_local_time())
}

/// `TimeSpan.FromXxx(double)`: the value times the unit, truncated to ticks.
fn time_span(value: f64, ticks_per_unit: i64) -> Result<i64, DateError> {
    let ticks = value * ticks_per_unit as f64;
    if ticks.is_nan() || ticks > i64::MAX as f64 || ticks < i64::MIN as f64 {
        return Err(DateError::new(
            OVERFLOW_EXCEPTION,
            "TimeSpan overflowed because the duration is too long.",
        ));
    }
    Ok(ticks as i64)
}

/// `DateTimeUtil.FromTimeAgo`: "2 hours 1 day ago", "5 mins", "now"... as
/// local time (kind `Local`).
pub fn from_time_ago(input: &str, now: DateTime<FixedOffset>) -> Result<NetDateTime, DateError> {
    let local_now = NetDateTime::now(now);
    let s = parseutil::net_lower(input);
    if s.contains("now") {
        return Ok(local_now);
    }
    let s = s.replace(',', "").replace("ago", "").replace("and", "");

    let mut time_ago: i64 = 0;
    for caps in TIME_AGO_PART.captures_iter(s.as_str()).flatten() {
        let val = parseutil::coerce_float(&caps[1]).map_err(DateError::format)?;
        let unit = &caps[2];
        let span = if unit.contains("sec") || unit == "s" {
            time_span(f64::from(val), TICKS_PER_SECOND)?
        } else if unit.contains("min") || unit == "m" {
            time_span(f64::from(val), TICKS_PER_MINUTE)?
        } else if unit.contains("hour") || unit.contains("hr") || unit == "h" {
            time_span(f64::from(val), TICKS_PER_HOUR)?
        } else if unit.contains("day") || unit == "d" {
            time_span(f64::from(val), TICKS_PER_DAY)?
        } else if unit.contains("week") || unit.contains("wk") || unit == "w" {
            // The original multiplies in single precision.
            time_span(f64::from(val * 7.0), TICKS_PER_DAY)?
        } else if unit.contains("month") || unit == "mo" {
            time_span(f64::from(val * 30.0), TICKS_PER_DAY)?
        } else if unit.contains("year") || unit == "y" {
            time_span(f64::from(val * 365.0), TICKS_PER_DAY)?
        } else {
            return Err(DateError::invalid_date(format!(
                "TimeAgo parsing failed, unknown unit: {unit}"
            )));
        };
        time_ago = time_ago.checked_add(span).ok_or_else(|| {
            DateError::new(
                OVERFLOW_EXCEPTION,
                "TimeSpan overflowed because the duration is too long.",
            )
        })?;
    }

    local_now
        .ticks
        .checked_sub(time_ago)
        .and_then(|t| NetDateTime::from_ticks(t, DateTimeKind::Local, local_now.local_offset))
        .ok_or_else(|| DateError::new(OUT_OF_RANGE_EXCEPTION, DATE_ARITHMETIC))
}

/// `DateTimeUtil.FromFuzzyTime`: a date and/or a time found anywhere in
/// the text (`DateTimeRoutines`), US order unless `format` is "UK". Kind
/// `Unspecified`.
pub fn from_fuzzy_time(
    s: &str,
    format: Option<&str>,
    now: DateTime<FixedOffset>,
) -> Result<NetDateTime, DateError> {
    let dt_format = if format == Some("UK") {
        DateFormat::UkDate
    } else {
        DateFormat::UsDate
    };
    let default = NetDateTime::now(now);
    match try_parse_date_or_time(s, dt_format, default.ticks)? {
        Some(ticks) => Ok(NetDateTime {
            ticks,
            kind: DateTimeKind::Unspecified,
            local_offset: *now.offset(),
        }),
        None => Err(DateError::invalid_date(format!(
            "FromFuzzyTime parsing failed for string {s}"
        ))),
    }
}

/// `DateTimeUtil.FromUnknown`, the Cardigann `fuzzytime` filter and the
/// `date` field: tried in the original's order (RFC 1123 pattern, Unix
/// timestamp, "now", "... ago", today/yesterday/tomorrow, "<weekday> at",
/// a missing year added, then `FromFuzzyTime`). Any failure becomes an
/// `InvalidDateException` "DateTime parsing failed for \"{str}\": {ex}",
/// where `{ex}` is the inner exception's type and message (the original
/// also prints its stack trace).
pub fn from_unknown(
    input: &str,
    format: Option<&str>,
    now: DateTime<FixedOffset>,
) -> Result<NetDateTime, DateError> {
    let mut s = input.trim().to_string();
    from_unknown_inner(&mut s, format, now).map_err(|ex| {
        DateError::invalid_date(format!(
            "DateTime parsing failed for \"{s}\": {}: {}",
            ex.exception, ex.message
        ))
    })
}

fn from_unknown_inner(
    s: &mut String,
    format: Option<&str>,
    now: DateTime<FixedOffset>,
) -> Result<NetDateTime, DateError> {
    if let Ok(parsed) = parse_exact(s, RFC1123Z_PATTERN, now) {
        return Ok(parsed);
    }

    // A Unix timestamp.
    if s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(stamp) = s.parse::<i64>() {
            return unix_timestamp_to_date_time(stamp, now);
        }
    }

    if parseutil::net_lower(s).contains("now") {
        return Ok(NetDateTime::utc_now(now));
    }

    // ... ago
    if first(&TIME_AGO, s).is_some() {
        return from_time_ago(s, now);
    }

    // Today, yesterday and tomorrow, with an optional time: today's date
    // in UTC (kind `Unspecified`), plus that time, minus or plus a day.
    for (regex, days) in [(&*TODAY, 0), (&*YESTERDAY, -1), (&*TOMORROW, 1)] {
        if let Some(m) = first(regex, s) {
            let time = s.replace(&m[0], "");
            let dt = utc_today(now) + parse_time_span(&time, now)? + days * TICKS_PER_DAY;
            return unspecified(dt, now);
        }
    }

    // [day of the week] at ... (eg: Saturday at 14:22)
    if let Some(m) = first(&DAYS_OF_WEEK, s) {
        let time = s.replace(&m[0], "");
        let mut dt = utc_today(now) + parse_time_span(&time, now)?;
        let name = parseutil::net_lower(&m[1]);
        let dow = [
            "sunday",
            "monday",
            "tuesday",
            "wednesday",
            "thursday",
            "friday",
            "saturday",
        ]
        .iter()
        .position(|d| name.starts_with(d))
        .unwrap_or(0) as i64;
        while (dt.div_euclid(TICKS_PER_DAY) + 1).rem_euclid(7) != dow {
            dt -= TICKS_PER_DAY;
        }
        return unspecified(dt, now);
    }

    let year = ymd(NetDateTime::now(now).ticks).0;

    // Add a missing year.
    if let Some(m) = first(&MISSING_YEAR, s) {
        let date = m[1].to_string();
        *s = s.replace(&date, &format!("{year}-{date}"));
    }

    // Add a missing year, second form.
    if let Some(m) = first(&MISSING_YEAR2, s) {
        *s = format!("{} {year} {}", &m[1], &m[2]);
    }

    from_fuzzy_time(s, format, now)
}

fn utc_today(now: DateTime<FixedOffset>) -> i64 {
    let utc = NetDateTime::utc_now(now).ticks;
    utc - utc.rem_euclid(TICKS_PER_DAY)
}

fn unspecified(ticks: i64, now: DateTime<FixedOffset>) -> Result<NetDateTime, DateError> {
    NetDateTime::from_ticks(ticks, DateTimeKind::Unspecified, *now.offset())
        .ok_or_else(|| DateError::new(OUT_OF_RANGE_EXCEPTION, DATE_ARITHMETIC))
}

/// `DateTimeUtil.ParseTimeSpan`: `DateTime.Parse(time).TimeOfDay`, zero
/// for blank text. An offset makes the result local time.
fn parse_time_span(time: &str, now: DateTime<FixedOffset>) -> Result<i64, DateError> {
    if time.trim().is_empty() {
        return Ok(0);
    }
    let (value, offset) = net_date::parse(time, now.naive_local()).ok_or_else(|| {
        DateError::format(format!("String '{time}' was not recognized as a valid DateTime."))
    })?;
    let to_local = offset.map_or(0, |o| now.offset().local_minus_utc() - o);
    let ticks = naive_to_ticks(value).unwrap_or(0) + i64::from(to_local) * TICKS_PER_SECOND;
    Ok(ticks.rem_euclid(TICKS_PER_DAY))
}

/// `DateTimeUtil.ParseDateTimeGoLang`, the Cardigann `dateparse` and
/// `timeparse` filters: the layout is first tried as a .NET pattern (when
/// it has a y, h or d), then converted from Go's reference date
/// ("2006-01-02 15:04:05 -07:00") to a .NET pattern and parsed with
/// `DateTime.ParseExact` (invariant culture, no styles).
///
/// A failure is an `InvalidDateException` "Error while parsing DateTime
/// ...", which `dateparse` swallows. As in the original, that message goes
/// through `string.Format`: a brace in the date or the layout makes it a
/// `FormatException` instead (or puts the inner exception in place of a
/// `{0}`).
pub fn parse_date_time_golang(
    date: &str,
    layout: &str,
    now: DateTime<FixedOffset>,
) -> Result<NetDateTime, DateError> {
    let date = date.trim();

    let lower = parseutil::net_lower(layout);
    if lower.contains(['y', 'h', 'd']) {
        // `TryParseExact` throws, rather than fail, on an unknown
        // one-letter format ("h"): nothing catches that.
        if !date.is_empty() && is_unknown_standard_format(layout) {
            return Err(Failure::InvalidString.error(date, layout));
        }
        if let Ok(parsed) = parse_exact(date, layout, now) {
            return Ok(parsed);
        }
    }

    let format = golang_layout_to_net(layout);
    parse_exact(date, &format, now).map_err(|ex| {
        let message = format!(
            "Error while parsing DateTime \"{date}\", using layout \"{layout}\" ({format}): {}",
            ex.message
        );
        // In .NET the argument is the exception's text, its stack trace on
        // the next lines.
        match net_string_format(&message, &format!("{}: {}\n", ex.exception, ex.message)) {
            Ok(text) => DateError::invalid_date(text),
            Err(e) => e,
        }
    })
}

/// The original's conversion of a Go layout into a .NET pattern, replace
/// by replace.
pub fn golang_layout_to_net(layout: &str) -> String {
    const STEPS: &[(&str, &str)] = &[
        // year
        ("2006", "yyyy"),
        ("06", "yy"),
        // month
        ("January", "MMMM"),
        ("Jan", "MMM"),
        ("01", "MM"),
        // day
        ("Monday", "dddd"),
        ("Mon", "ddd"),
        ("02", "dd"),
        ("2", "d"),
        // hours/minutes/seconds
        ("05", "ss"),
        ("15", "HH"),
        ("03", "hh"),
        ("3", "h"),
        ("04", "mm"),
        ("4", "m"),
        ("5", "s"),
        // month again
        ("1", "M"),
        // fractional seconds
        (".0000", "ffff"),
        (".000", "fff"),
        (".00", "ff"),
        (".0", "f"),
        (".9999", "FFFF"),
        (".999", "FFF"),
        (".99", "FF"),
        (".9", "F"),
        // AM/PM
        ("PM", "tt"),
        ("pm", "tt"),
        // timezones
        ("Z07:00", "'Z'zzz"),
        ("Z07", "'Z'zz"),
        ("Z07:00", "'Z'zzz"),
        ("Z07", "'Z'zz"),
        ("-07:00", "zzz"),
        ("-07", "zz"),
    ];
    let mut format = layout.to_string();
    for (from, to) in STEPS {
        format = format.replace(from, to);
    }
    format
}

/// `string.Format(message, arg)` with one argument: `{{` and `}}` are
/// braces, `{0...}` is the argument, anything else a `FormatException`.
fn net_string_format(message: &str, arg: &str) -> Result<String, DateError> {
    let chars: Vec<char> = message.chars().collect();
    let bad = |pos: usize, what: &str| {
        DateError::format(format!(
            "Input string was not in a correct format. Failure to parse near offset {pos}. {what}"
        ))
    };
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '{' if chars.get(i + 1) == Some(&'{') => {
                out.push('{');
                i += 2;
            }
            '}' if chars.get(i + 1) == Some(&'}') => {
                out.push('}');
                i += 2;
            }
            '}' => {
                return Err(bad(
                    i + 1,
                    "Unexpected closing brace without a corresponding opening brace.",
                ))
            }
            '{' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return Err(bad(i, "Expected an ASCII digit."));
                }
                let index: String = chars[start..i].iter().collect();
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(bad(i, "Expected a closing brace."));
                }
                if index.parse::<usize>() != Ok(0) {
                    return Err(DateError::format(
                        "Index (zero based) must be greater than or equal to zero and less than the size of the \
                         argument list.",
                    ));
                }
                out.push_str(arg);
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// DateTimeRoutines
// ---------------------------------------------------------------------------

/// `DateTimeRoutines.DateTimeFormat`: the order of day and month in
/// "01/02/2008".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateFormat {
    UsDate,
    UkDate,
}

/// The time patterns of `TryParseTime`, for one time zone list.
struct TimePatterns {
    after_date_offset: Regex,
    after_date: Regex,
    before_date: Regex,
    within_date: Regex,
    anywhere_offset: Regex,
    anywhere: Regex,
}

impl TimePatterns {
    fn new(time_zone_r: &str) -> TimePatterns {
        TimePatterns {
            // <date> hh:mm:ss <UTC offset>
            after_date_offset: re(
                r"(?<=^\s*,?\s+|^\s*at\s*|^\s*[T\-]\s*)(?'hour'\d{2})\s*:\s*(?'minute'\d{2})\s*:\s*(?'second'\d{2})\s+(?'offset_sign'[\+\-])(?'offset_hh'\d{2}):?(?'offset_mm'\d{2})(?=$|[^\d\w])",
            ),
            // <date> [h]h:mm[:ss] [PM/AM] [UTC/GMT]
            after_date: re(&format!(
                r"(?<=^\s*,?\s+|^\s*at\s*|^\s*[T\-]\s*)(?'hour'\d{{1,2}})\s*:\s*(?'minute'\d{{2}})\s*(?::\s*(?'second'\d{{2}}))?(?:\s*(?'ampm'AM|am|PM|pm))?{time_zone_r}(?=$|[^\d\w])"
            )),
            // [h]h:mm:ss [PM/AM] [UTC/GMT] <date>
            before_date: re(&format!(
                r"(?<=^|[^\d])(?'hour'\d{{1,2}})\s*:\s*(?'minute'\d{{2}})\s*(?::\s*(?'second'\d{{2}}))?(?:\s*(?'ampm'AM|am|PM|pm))?{time_zone_r}(?=$|[\s,]+)"
            )),
            // [h]h:mm:ss [PM/AM] [UTC/GMT] within <date>
            within_date: re(&format!(
                r"(?<=^|[^\d])(?'hour'\d{{1,2}})\s*:\s*(?'minute'\d{{2}})\s*(?::\s*(?'second'\d{{2}}))?(?:\s*(?'ampm'AM|am|PM|pm))?{time_zone_r}(?=$|[\s,]+)"
            )),
            // hh:mm:ss <UTC offset>
            anywhere_offset: re(
                r"(?<=^|\s+|\s*T\s*)(?'hour'\d{2})\s*:\s*(?'minute'\d{2})\s*:\s*(?'second'\d{2})\s+(?'offset_sign'[\+\-])(?'offset_hh'\d{2}):?(?'offset_mm'\d{2})?(?=$|[^\d\w])",
            ),
            // [h]h:mm[:ss] [PM/AM] [UTC/GMT]
            anywhere: re(&format!(
                r"(?<=^|\s+|\s*T\s*)(?'hour'\d{{1,2}})\s*:\s*(?'minute'\d{{2}})\s*(?::\s*(?'second'\d{{2}}))?(?:\s*(?'ampm'AM|am|PM|pm))?{time_zone_r}(?=$|[^\d\w])"
            )),
        }
    }
}

static US_TIME: LazyLock<TimePatterns> =
    LazyLock::new(|| TimePatterns::new(r"(?:\s*(?'time_zone'UTC|GMT|CST|EST))?"));
static UK_TIME: LazyLock<TimePatterns> =
    LazyLock::new(|| TimePatterns::new(r"(?:\s*(?'time_zone'UTC|GMT))?"));

// dd/mm/yy
static DATE_SLASHED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?<=^|[^\d])(?'day'\d{1,2})\s*(?'separator'[\\/\.])+\s*(?'month'\d{1,2})\s*\k'separator'+\s*(?'year'\d{2}|\d{4})(?=$|[^\d])",
    )
});
// [yy]yy-mm-dd
static DATE_ISO: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?<=^|[^\d])(?'year'\d{2}|\d{4})\s*(?'separator'[\-])\s*(?'month'\d{1,2})\s*\k'separator'+\s*(?'day'\d{1,2})(?=$|[^\d])",
    )
});
// month dd yyyy
static DATE_MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[^\d\w])(?'month'Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[uarychilestmbro]*\s+(?'day'\d{1,2})(?:-?st|-?th|-?rd|-?nd)?\s*,?\s*(?'year'\d{4})(?=$|[^\d\w])",
    )
});
// dd month [yy]yy
static DATE_DAY_MONTH_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[^\d\w:])(?'day'\d{1,2})(?:-?st\s+|-?th\s+|-?rd\s+|-?nd\s+|-|\s+)(?'month'Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[uarychilestmbro]*(?:\s*,?\s*|-)'?(?'year'\d{2}|\d{4})(?=$|[^\d\w])",
    )
});
// yyyy month dd
static DATE_YEAR_MONTH_DAY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[^\d\w])(?'year'\d{4})\s+(?'month'Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[uarychilestmbro]*\s+(?'day'\d{1,2})(?:-?st|-?th|-?rd|-?nd)?(?=$|[^\d\w])",
    )
});
// month dd hh:mm:ss MDT|UTC yyyy
static DATE_UNIX_DATE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[^\d\w])(?'month'Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[uarychilestmbro]*\s+(?'day'\d{1,2})\s+\d{2}\:\d{2}\:\d{2}\s+(?:MDT|UTC)\s+(?'year'\d{4})(?=$|[^\d\w])",
    )
});
// month dd [yyyy]
static DATE_MONTH_DAY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[^\d\w])(?'month'Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[uarychilestmbro]*\s+(?'day'\d{1,2})(?:-?st|-?th|-?rd|-?nd)?(?:\s*,?\s*(?'year'\d{4}))?(?=$|[^\d\w])",
    )
});

/// A date found in a text: where it is, and its ticks.
struct FoundDate {
    index: usize,
    length: usize,
    ticks: i64,
}

/// A time found in a text, with its UTC offset when it has one.
struct FoundTime {
    hour: i32,
    minute: i32,
    second: i32,
    offset: Option<i64>,
}

/// `DateTimeRoutines.TryParseDateOrTime`: the date and time found in
/// `s`, as ticks (`DateTime` of the result). `default_ticks` is
/// `DefaultDate` (`DateTime.Now`), which gives a missing date or year.
fn try_parse_date_or_time(s: &str, format: DateFormat, default_ticks: i64) -> Result<Option<i64>, DateError> {
    let (dy, dm, dd) = ymd(default_ticks);
    let Some(date) = try_parse_date(s, format, dy)? else {
        let Some(time) = try_parse_time(s, format, None)? else {
            return Ok(None);
        };
        return Ok(ticks_of(dy, dm, dd, time.hour, time.minute, time.second));
    };
    let Some(time) = try_parse_time(s, format, Some(&date))? else {
        return Ok(Some(date.ticks));
    };
    let ticks = date.ticks
        + i64::from(time.hour) * TICKS_PER_HOUR
        + i64::from(time.minute) * TICKS_PER_MINUTE
        + i64::from(time.second) * TICKS_PER_SECOND;
    // `ParsedDateTime` adds an offset under 12 hours to the date, which
    // throws past the last day .NET knows.
    if let Some(offset) = time.offset {
        if offset.abs() < 12 * TICKS_PER_HOUR && !(0..=MAX_TICKS).contains(&(ticks + offset)) {
            return Err(DateError::new(OUT_OF_RANGE_EXCEPTION, DATE_ARITHMETIC));
        }
    }
    Ok(Some(ticks))
}

/// `DateTimeRoutines.TryParseTime`.
fn try_parse_time(
    s: &str,
    format: DateFormat,
    date: Option<&FoundDate>,
) -> Result<Option<FoundTime>, DateError> {
    let patterns = match format {
        DateFormat::UsDate => &*US_TIME,
        DateFormat::UkDate => &*UK_TIME,
    };
    let m = match date {
        Some(d) => {
            let after = &s[d.index + d.length..];
            first(&patterns.after_date_offset, after)
                .or_else(|| first(&patterns.after_date, after))
                .or_else(|| first(&patterns.before_date, &s[..d.index]))
                .or_else(|| first(&patterns.within_date, &s[d.index..d.index + d.length]))
        }
        None => first(&patterns.anywhere_offset, s).or_else(|| first(&patterns.anywhere, s)),
    };
    let Some(m) = m else {
        return Ok(None);
    };

    let mut hour = parse_int(group(&m, "hour"))?;
    if !(0..=23).contains(&hour) {
        return Ok(None);
    }
    let minute = parse_int(group(&m, "minute"))?;
    if !(0..=59).contains(&minute) {
        return Ok(None);
    }
    let mut second = 0;
    if !group(&m, "second").is_empty() {
        second = parse_int(group(&m, "second"))?;
        if !(0..=59).contains(&second) {
            return Ok(None);
        }
    }
    let ampm = group(&m, "ampm");
    if ampm.eq_ignore_ascii_case("PM") && hour < 12 {
        hour += 12;
    } else if ampm.eq_ignore_ascii_case("AM") && hour == 12 {
        hour -= 12;
    }

    let offset = if let Some(hh) = m.name("offset_hh") {
        let hh = parse_int(hh.as_str())?;
        let mm = m.name("offset_mm").map_or(Ok(0), |v| parse_int(v.as_str()))?;
        let span = i64::from(hh) * TICKS_PER_HOUR + i64::from(mm) * TICKS_PER_MINUTE;
        Some(if group(&m, "offset_sign") == "-" {
            -span
        } else {
            span
        })
    } else {
        match m.name("time_zone").map(|z| z.as_str()) {
            Some("CST") => Some(-6 * TICKS_PER_HOUR),
            Some("EST") => Some(-5 * TICKS_PER_HOUR),
            Some(_) => Some(0),
            None => None,
        }
    };
    Ok(Some(FoundTime {
        hour,
        minute,
        second,
        offset,
    }))
}

/// `DateTimeRoutines.TryParseDate`.
fn try_parse_date(s: &str, format: DateFormat, default_year: i32) -> Result<Option<FoundDate>, DateError> {
    if s.is_empty() {
        return Ok(None);
    }

    if let Some(m) = first(&DATE_SLASHED, s) {
        let (year, day, month) = (
            parse_int(group(&m, "year"))?,
            parse_int(group(&m, "day"))?,
            parse_int(group(&m, "month"))?,
        );
        // US dates put the month first.
        let date = match format {
            DateFormat::UsDate => convert_to_date(year, day, month),
            DateFormat::UkDate => convert_to_date(year, month, day),
        };
        let whole = m.get(0).expect("group 0");
        return Ok(date.map(|ticks| FoundDate {
            index: whole.start(),
            length: whole.end() - whole.start(),
            ticks,
        }));
    }

    if let Some(m) = first(&DATE_ISO, s) {
        let date = convert_to_date(
            parse_int(group(&m, "year"))?,
            parse_int(group(&m, "month"))?,
            parse_int(group(&m, "day"))?,
        );
        let whole = m.get(0).expect("group 0");
        return Ok(date.map(|ticks| FoundDate {
            index: whole.start(),
            length: whole.end() - whole.start(),
            ticks,
        }));
    }

    let m = first(&DATE_MONTH_DAY_YEAR, s)
        .or_else(|| first(&DATE_DAY_MONTH_YEAR, s))
        .or_else(|| first(&DATE_YEAR_MONTH_DAY, s))
        .or_else(|| first(&DATE_UNIX_DATE, s))
        .or_else(|| first(&DATE_MONTH_DAY, s));
    let Some(m) = m else {
        return Ok(None);
    };

    // Only these spellings: "jan", or "JUL", give no month.
    let month = match group(&m, "month") {
        "Jan" | "JAN" => 1,
        "Feb" | "FEB" => 2,
        "Mar" | "MAR" => 3,
        "Apr" | "APR" => 4,
        "May" | "MAY" => 5,
        "Jun" | "JUN" => 6,
        "Jul" => 7,
        "Aug" | "AUG" => 8,
        "Sep" | "SEP" => 9,
        "Oct" | "OCT" => 10,
        "Nov" | "NOV" => 11,
        "Dec" | "DEC" => 12,
        _ => -1,
    };
    let year = match group(&m, "year") {
        "" => default_year,
        y => parse_int(y)?,
    };
    let date = convert_to_date(year, month, parse_int(group(&m, "day"))?);
    let whole = m.get(0).expect("group 0");
    Ok(date.map(|ticks| FoundDate {
        index: whole.start(),
        length: whole.end() - whole.start(),
        ticks,
    }))
}

/// `DateTimeRoutines.ConvertToDate`: two-digit years 31-99 are 19xx,
/// 00-30 20xx; three-digit years fail.
fn convert_to_date(year: i32, month: i32, day: i32) -> Option<i64> {
    let year = if year >= 100 {
        if year < 1000 {
            return None;
        }
        year
    } else if year > 30 {
        year + 1900
    } else {
        year + 2000
    };
    ticks_of(year, month, day, 0, 0, 0)
}

// ---------------------------------------------------------------------------
// DateTime.ParseExact
// ---------------------------------------------------------------------------

/// Why `ParseExact` failed, as .NET words it.
enum Failure {
    BadDateTime,
    Calendar,
    BadDayOfWeek,
    OffsetOutOfRange,
    DateOutOfRange,
    Repeat(char),
    BadQuote(char),
    BadFormatSpecifier,
    InvalidString,
}

impl Failure {
    fn error(&self, s: &str, format: &str) -> DateError {
        DateError::format(match self {
            Failure::BadDateTime => format!("String '{s}' was not recognized as a valid DateTime."),
            Failure::Calendar => format!(
                "The DateTime represented by the string '{s}' is not supported in calendar \
                 'System.Globalization.GregorianCalendar'."
            ),
            Failure::BadDayOfWeek => {
                format!("String '{s}' was not recognized as a valid DateTime because the day of week was incorrect.")
            }
            Failure::OffsetOutOfRange => {
                format!("The time zone offset of string '{s}' must be within plus or minus 14 hours.")
            }
            Failure::DateOutOfRange => {
                format!("The DateTime represented by the string '{s}' is out of range.")
            }
            Failure::Repeat(c) => {
                format!("DateTime pattern '{c}' appears more than once with different values.")
            }
            Failure::BadQuote(c) => {
                format!("Cannot find a matching quote character for the character '{c}'.")
            }
            Failure::BadFormatSpecifier => format!("Format specifier '{format}' was invalid."),
            Failure::InvalidString => "Input string was not in a correct format.".to_string(),
        })
    }
}

/// .NET's `__DTString`: a text and the index of the last character used.
struct DtString {
    chars: Vec<char>,
    index: isize,
}

impl DtString {
    fn new(s: &str) -> DtString {
        DtString {
            chars: s.chars().collect(),
            index: -1,
        }
    }

    fn len(&self) -> isize {
        self.chars.len() as isize
    }

    fn at(&self, i: isize) -> Option<char> {
        usize::try_from(i).ok().and_then(|i| self.chars.get(i).copied())
    }

    fn current(&self) -> char {
        self.at(self.index).unwrap_or('\0')
    }

    fn get_next(&mut self) -> bool {
        self.index += 1;
        self.index < self.len()
    }

    /// `Match(char)`: past the end, the index stays moved.
    fn match_char(&mut self, ch: char) -> bool {
        self.index += 1;
        if self.index >= self.len() {
            return false;
        }
        if self.current() == ch {
            return true;
        }
        self.index -= 1;
        false
    }

    /// `Match(string)`, ordinal: on failure the index stays moved.
    fn match_str(&mut self, target: &str) -> bool {
        self.index += 1;
        if self.index >= self.len() {
            return false;
        }
        let target: Vec<char> = target.chars().collect();
        if target.len() as isize > self.len() - self.index {
            return false;
        }
        let start = self.index as usize;
        if self.chars[start..start + target.len()] == target[..] {
            self.index += target.len() as isize - 1;
            return true;
        }
        false
    }

    /// `MatchSpecifiedWord`: `target`, ignoring case, at the current index.
    fn match_specified_word(&self, target: &str) -> bool {
        let target: Vec<char> = target.chars().collect();
        let Ok(start) = usize::try_from(self.index) else {
            return false;
        };
        start + target.len() <= self.chars.len()
            && self.chars[start..start + target.len()]
                .iter()
                .zip(&target)
                .all(|(a, b)| eq_ignore_case(*a, *b))
    }

    /// `MatchWord`: `target`, ignoring case, at the index, not followed by
    /// a letter; the index then points past it.
    fn match_word(&mut self, target: &str) -> bool {
        let target: Vec<char> = target.chars().collect();
        if target.len() as isize > self.len() - self.index {
            return false;
        }
        let start = self.index as usize;
        if !self.chars[start..start + target.len()]
            .iter()
            .zip(&target)
            .all(|(a, b)| eq_ignore_case(*a, *b))
        {
            return false;
        }
        let next = start + target.len();
        if self.chars.get(next).is_some_and(|c| c.is_alphabetic()) {
            return false;
        }
        self.index = next as isize;
        true
    }

    fn get_next_digit(&mut self) -> bool {
        self.index += 1;
        self.index < self.len() && self.current().is_ascii_digit()
    }

    fn digit(&self) -> i32 {
        self.current() as i32 - '0' as i32
    }

    /// `GetRepeatCount`: how many times the current character repeats,
    /// the index then on the last of them.
    fn get_repeat_count(&mut self) -> usize {
        let ch = self.current();
        let mut pos = self.index + 1;
        while self.at(pos) == Some(ch) {
            pos += 1;
        }
        let count = (pos - self.index) as usize;
        self.index = pos - 1;
        count
    }
}

fn eq_ignore_case(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeMark {
    NotSet,
    Am,
    Pm,
}

/// What `ParseExact` has read so far.
struct Parsed {
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    second: i32,
    fraction: f64,
    day_of_week: i32,
    time_mark: TimeMark,
    hour12: bool,
    two_digit_year: bool,
    time_zone_used: bool,
    time_zone_offset: i64,
}

/// `ParseDigits`: 1 means one or two digits, any other count exactly that.
fn parse_digits(s: &mut DtString, len: usize) -> Option<i32> {
    if len == 1 {
        parse_digits_range(s, 1, 2)
    } else {
        parse_digits_range(s, len, len)
    }
}

fn parse_digits_range(s: &mut DtString, min: usize, max: usize) -> Option<i32> {
    let start = s.index;
    let mut value: i32 = 0;
    let mut count = 0;
    while count < max {
        if !s.get_next_digit() {
            s.index -= 1;
            break;
        }
        value = value.wrapping_mul(10).wrapping_add(s.digit());
        count += 1;
    }
    if count < min {
        s.index = start;
        return None;
    }
    Some(value)
}

/// `ParseFractionExact`: the fraction read, and whether all digits were there.
fn parse_fraction_exact(s: &mut DtString, max: usize, result: &mut f64) -> bool {
    if !s.get_next_digit() {
        s.index -= 1;
        return false;
    }
    let mut value = f64::from(s.digit());
    let mut len = 1;
    while len < max {
        if !s.get_next_digit() {
            s.index -= 1;
            break;
        }
        value = value * 10.0 + f64::from(s.digit());
        len += 1;
    }
    *result = value / 10_f64.powi(len as i32);
    len == max
}

/// `ParseSign`.
fn parse_sign(s: &mut DtString) -> Option<bool> {
    if !s.get_next() {
        return None;
    }
    match s.current() {
        '+' => Some(true),
        '-' => Some(false),
        _ => None,
    }
}

/// `ParseTimeZoneOffset`: `z` and `zz` hours, `zzz` and longer hours, an
/// optional colon and minutes. In ticks.
fn parse_time_zone_offset(s: &mut DtString, len: usize) -> Option<i64> {
    let positive = parse_sign(s)?;
    let (hours, minutes) = if len <= 2 {
        (parse_digits(s, len)?, 0)
    } else {
        let hours = parse_digits(s, 1)?;
        if !s.match_str(":") {
            s.index -= 1;
        }
        (hours, parse_digits(s, 2)?)
    };
    if !(0..60).contains(&minutes) {
        return None;
    }
    let span = i64::from(hours) * TICKS_PER_HOUR + i64::from(minutes) * TICKS_PER_MINUTE;
    Some(if positive { span } else { -span })
}

/// The longest of `names` (ignoring case) at the next character; its
/// position in the list.
fn match_longest(s: &mut DtString, names: &[&str]) -> Option<usize> {
    if !s.get_next() {
        return None;
    }
    let mut best: Option<(usize, usize)> = None;
    for (i, name) in names.iter().enumerate() {
        let len = name.chars().count();
        if s.match_specified_word(name) && best.is_none_or(|(_, l)| len > l) {
            best = Some((i, len));
        }
    }
    let (i, len) = best?;
    s.index += len as isize - 1;
    Some(i)
}

/// `CheckNewValue`: a value given twice must be the same.
fn check_new_value(current: &mut i32, value: i32, pattern: char) -> Result<(), Failure> {
    if *current == -1 {
        *current = value;
        Ok(())
    } else if *current != value {
        Err(Failure::Repeat(pattern))
    } else {
        Ok(())
    }
}

/// `TryParseQuoteString`: the text of a quoted literal and the characters
/// it takes in the format, quotes included.
fn parse_quote_string(format: &[char], pos: usize) -> Option<(String, usize)> {
    let quote = format[pos];
    let mut i = pos + 1;
    let mut text = String::new();
    while i < format.len() {
        let ch = format[i];
        i += 1;
        if ch == quote {
            return Some((text, i - pos));
        }
        if ch == '\\' {
            text.push(*format.get(i)?);
            i += 1;
        } else {
            text.push(ch);
        }
    }
    None
}

fn is_unknown_standard_format(format: &str) -> bool {
    let mut chars = format.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if expand_standard_format(c).is_none())
}

/// The invariant culture's standard formats, as `ParseExact` and
/// `ToString` expand a one-letter format.
fn expand_standard_format(c: char) -> Option<&'static str> {
    Some(match c {
        'd' => "MM/dd/yyyy",
        'D' => "dddd, dd MMMM yyyy",
        'f' => "dddd, dd MMMM yyyy HH:mm",
        'F' => "dddd, dd MMMM yyyy HH:mm:ss",
        'g' => "MM/dd/yyyy HH:mm",
        'G' => "MM/dd/yyyy HH:mm:ss",
        'm' | 'M' => "MMMM dd",
        'o' | 'O' => "yyyy'-'MM'-'dd'T'HH':'mm':'ss.fffffffK",
        'r' | 'R' => "ddd, dd MMM yyyy HH':'mm':'ss 'GMT'",
        's' => "yyyy'-'MM'-'dd'T'HH':'mm':'ss",
        't' => "HH:mm",
        'T' => "HH:mm:ss",
        'u' => "yyyy'-'MM'-'dd HH':'mm':'ss'Z'",
        'U' => "dddd, dd MMMM yyyy HH:mm:ss",
        'y' | 'Y' => "yyyy MMMM",
        _ => return None,
    })
}

/// `DateTime.ParseExact(s, format, CultureInfo.InvariantCulture)` with
/// `DateTimeStyles.None`: the whole text must follow the pattern, no
/// white space allowed beyond what the pattern has. With an offset (`z`,
/// `K`, `Z`, `GMT`) the result is converted to local time (kind `Local`),
/// otherwise it is `Unspecified`; a missing date is today's.
pub fn parse_exact(s: &str, format: &str, now: DateTime<FixedOffset>) -> Result<NetDateTime, DateError> {
    do_strict_parse(s, format, now).map_err(|f| f.error(s, format))
}

fn do_strict_parse(s: &str, format: &str, now: DateTime<FixedOffset>) -> Result<NetDateTime, Failure> {
    if s.is_empty() {
        return Err(Failure::BadDateTime);
    }
    if format.is_empty() {
        return Err(Failure::BadFormatSpecifier);
    }
    let mut format_chars: Vec<char> = format.chars().collect();
    // "U" is universal time.
    let universal = format == "U";
    if format_chars.len() == 1 {
        format_chars = expand_standard_format(format_chars[0])
            .ok_or(Failure::InvalidString)?
            .chars()
            .collect();
    }

    let mut str = DtString::new(s);
    let mut fmt = DtString {
        chars: format_chars,
        index: -1,
    };
    let mut p = Parsed {
        year: -1,
        month: -1,
        day: -1,
        hour: -1,
        minute: -1,
        second: -1,
        fraction: -1.0,
        day_of_week: -1,
        time_mark: TimeMark::NotSet,
        hour12: false,
        two_digit_year: false,
        time_zone_used: false,
        time_zone_offset: 0,
    };

    while fmt.get_next() {
        parse_by_format(&mut str, &mut fmt, &mut p)?;
    }

    if str.index < str.len() - 1 {
        // Characters left over.
        return Err(Failure::BadDateTime);
    }

    if p.two_digit_year {
        if p.year >= 100 {
            return Err(Failure::BadDateTime);
        }
        // The invariant calendar's TwoDigitYearMax is 2049.
        p.year += if p.year > 49 { 1900 } else { 2000 };
    }

    if p.hour12 {
        if p.time_mark == TimeMark::NotSet {
            p.time_mark = TimeMark::Am;
        }
        if p.hour > 12 {
            return Err(Failure::BadDateTime);
        }
        if p.time_mark == TimeMark::Am {
            if p.hour == 12 {
                p.hour = 0;
            }
        } else if p.hour != 12 {
            p.hour += 12;
        }
    } else if (p.time_mark == TimeMark::Am && p.hour >= 12) || (p.time_mark == TimeMark::Pm && p.hour < 12) {
        return Err(Failure::BadDateTime);
    }

    // CheckDefaultDateTime: a missing year is this year, a missing date today.
    if p.year == -1 || p.month == -1 || p.day == -1 {
        let (ny, nm, nd) = ymd(NetDateTime::now(now).ticks);
        if p.month == -1 && p.day == -1 {
            if p.year == -1 {
                (p.year, p.month, p.day) = (ny, nm, nd);
            } else {
                (p.month, p.day) = (1, 1);
            }
        } else {
            if p.year == -1 {
                p.year = ny;
            }
            if p.month == -1 {
                p.month = 1;
            }
            if p.day == -1 {
                p.day = 1;
            }
        }
    }
    for v in [&mut p.hour, &mut p.minute, &mut p.second] {
        if *v == -1 {
            *v = 0;
        }
    }

    let mut ticks = ticks_of(p.year, p.month, p.day, p.hour, p.minute, p.second).ok_or(Failure::Calendar)?;
    if p.fraction > 0.0 {
        ticks += (p.fraction * TICKS_PER_SECOND as f64).round_ties_even() as i64;
        if ticks > MAX_TICKS {
            return Err(Failure::BadDateTime);
        }
    }

    if p.day_of_week != -1 && i64::from(p.day_of_week) != (ticks / TICKS_PER_DAY + 1) % 7 {
        return Err(Failure::BadDayOfWeek);
    }

    let local_offset = *now.offset();
    if universal {
        return Ok(NetDateTime {
            ticks,
            kind: DateTimeKind::Utc,
            local_offset,
        });
    }
    if p.time_zone_offset.abs() > 14 * TICKS_PER_HOUR {
        return Err(Failure::OffsetOutOfRange);
    }
    if !p.time_zone_used {
        return Ok(NetDateTime {
            ticks,
            kind: DateTimeKind::Unspecified,
            local_offset,
        });
    }

    // AdjustTimeZoneToLocal, with the fixed local offset.
    let local = i64::from(local_offset.local_minus_utc()) * TICKS_PER_SECOND;
    let mut result = ticks - p.time_zone_offset + local;
    if ticks < TICKS_PER_DAY && result < 0 {
        result += TICKS_PER_DAY;
    }
    NetDateTime::from_ticks(result, DateTimeKind::Local, local_offset).ok_or(Failure::DateOutOfRange)
}

/// `ParseByFormat`: one pattern element of the format against the text.
fn parse_by_format(s: &mut DtString, f: &mut DtString, p: &mut Parsed) -> Result<(), Failure> {
    let ch = f.current();
    match ch {
        'g' => {
            f.get_repeat_count();
            if match_longest(s, &["A.D.", "AD"]).is_none() {
                return Err(Failure::BadDateTime);
            }
        }
        'y' => {
            let len = f.get_repeat_count();
            if len <= 2 {
                p.two_digit_year = true;
            }
            let year = parse_digits(s, len).ok_or(Failure::BadDateTime)?;
            check_new_value(&mut p.year, year, ch)?;
        }
        'M' => {
            let len = f.get_repeat_count();
            let month = if len <= 2 {
                parse_digits(s, len).ok_or(Failure::BadDateTime)?
            } else {
                let names = if len == 3 {
                    &ABBREVIATED_MONTH_NAMES
                } else {
                    &MONTH_NAMES
                };
                match_longest(s, names).ok_or(Failure::BadDateTime)? as i32 + 1
            };
            check_new_value(&mut p.month, month, ch)?;
        }
        'd' => {
            let len = f.get_repeat_count();
            if len <= 2 {
                let day = parse_digits(s, len).ok_or(Failure::BadDateTime)?;
                check_new_value(&mut p.day, day, ch)?;
            } else {
                let names = if len == 3 {
                    &ABBREVIATED_DAY_NAMES
                } else {
                    &DAY_NAMES
                };
                let dow = match_longest(s, names).ok_or(Failure::BadDateTime)? as i32;
                check_new_value(&mut p.day_of_week, dow, ch)?;
            }
        }
        'F' | 'f' => {
            let len = f.get_repeat_count();
            if len > 7 {
                return Err(Failure::BadDateTime);
            }
            let mut fraction = 0.0;
            if !parse_fraction_exact(s, len, &mut fraction) && ch == 'f' {
                return Err(Failure::BadDateTime);
            }
            if p.fraction < 0.0 {
                p.fraction = fraction;
            } else if fraction != p.fraction {
                return Err(Failure::Repeat(ch));
            }
        }
        't' => {
            let len = f.get_repeat_count();
            let mark = if len == 1 {
                // The first letter of "AM" or "PM".
                if !s.get_next() {
                    return Err(Failure::BadDateTime);
                }
                match s.current().to_ascii_lowercase() {
                    'a' => TimeMark::Am,
                    'p' => TimeMark::Pm,
                    _ => return Err(Failure::BadDateTime),
                }
            } else {
                if !s.get_next() {
                    return Err(Failure::BadDateTime);
                }
                if s.match_specified_word("AM") {
                    s.index += 1;
                    TimeMark::Am
                } else if s.match_specified_word("PM") {
                    s.index += 1;
                    TimeMark::Pm
                } else {
                    return Err(Failure::BadDateTime);
                }
            };
            if p.time_mark == TimeMark::NotSet {
                p.time_mark = mark;
            } else if p.time_mark != mark {
                return Err(Failure::Repeat(ch));
            }
        }
        'h' | 'H' | 'm' | 's' => {
            if ch == 'h' {
                p.hour12 = true;
            }
            let len = f.get_repeat_count();
            let value = parse_digits(s, if len < 2 { 1 } else { 2 }).ok_or(Failure::BadDateTime)?;
            let target = match ch {
                'm' => &mut p.minute,
                's' => &mut p.second,
                _ => &mut p.hour,
            };
            check_new_value(target, value, ch)?;
        }
        'z' => {
            let len = f.get_repeat_count();
            let offset = parse_time_zone_offset(s, len).ok_or(Failure::BadDateTime)?;
            if p.time_zone_used && offset != p.time_zone_offset {
                return Err(Failure::Repeat('z'));
            }
            p.time_zone_offset = offset;
            p.time_zone_used = true;
        }
        'Z' => {
            if p.time_zone_used && p.time_zone_offset != 0 {
                return Err(Failure::Repeat('Z'));
            }
            p.time_zone_used = true;
            p.time_zone_offset = 0;
            s.index += 1;
            if !(s.match_word("GMT") || s.match_word("Z")) {
                return Err(Failure::BadDateTime);
            }
            s.index -= 1;
        }
        'K' => {
            if s.match_char('Z') {
                if p.time_zone_used && p.time_zone_offset != 0 {
                    return Err(Failure::Repeat('K'));
                }
                p.time_zone_used = true;
                p.time_zone_offset = 0;
            } else if s.match_char('+') || s.match_char('-') {
                s.index -= 1;
                let offset = parse_time_zone_offset(s, 3).ok_or(Failure::BadDateTime)?;
                if p.time_zone_used && offset != p.time_zone_offset {
                    return Err(Failure::Repeat('K'));
                }
                p.time_zone_offset = offset;
                p.time_zone_used = true;
            }
        }
        ':' | '/' => {
            if !s.match_char(ch) {
                return Err(Failure::BadDateTime);
            }
        }
        '"' | '\'' => {
            let pos = f.index as usize;
            let (text, len) = parse_quote_string(&f.chars, pos).ok_or(Failure::BadQuote(ch))?;
            f.index += len as isize - 1;
            for c in text.chars() {
                if !s.match_char(c) {
                    return Err(Failure::BadDateTime);
                }
            }
        }
        '%' => {
            // "%d": the next character is a pattern on its own.
            if f.index >= f.len() - 1 || f.at(f.index + 1) == Some('%') {
                return Err(Failure::BadDateTime);
            }
        }
        '\\' => {
            if !f.get_next() || !s.match_char(f.current()) {
                return Err(Failure::BadDateTime);
            }
        }
        '.' => {
            if !s.match_char(ch) {
                // ".FF" with no dot in the text: optional fraction, skipped.
                if f.get_next() && f.at(f.index + 1) == Some('F') {
                    f.index += 1;
                    f.get_repeat_count();
                    return Ok(());
                }
                return Err(Failure::BadDateTime);
            }
        }
        _ => {
            if ch == ' ' {
                if !s.match_char(ch) {
                    return Err(Failure::BadDateTime);
                }
            } else if f.match_specified_word("GMT") {
                // GMT in the format: the text is in UTC.
                f.index += 2;
                p.time_zone_used = true;
                p.time_zone_offset = 0;
                if !s.match_str("GMT") {
                    return Err(Failure::BadDateTime);
                }
            } else if !s.match_char(ch) {
                return Err(Failure::BadDateTime);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DateTime.ToString(format, InvariantCulture)
// ---------------------------------------------------------------------------

/// Zero-padded digits, as `FormatDigits` writes them.
#[cfg(test)]
fn push_digits(out: &mut String, value: i64, len: usize) {
    out.push_str(&format!("{value:0len$}"));
}

#[cfg(test)]
fn format_custom(dt: &NetDateTime, format: &str) -> Result<String, DateError> {
    let mut chars: Vec<char> = format.chars().collect();
    if chars.is_empty() {
        chars = vec!['G'];
    }
    if chars.len() == 1 {
        chars = expand_standard_format(chars[0])
            .ok_or_else(invalid_format)?
            .chars()
            .collect();
    }
    format_pattern(dt, &chars)
}

#[cfg(test)]
fn invalid_format() -> DateError {
    DateError::format("Input string was not in a correct format.")
}

/// `FormatCustomized`: a custom pattern, element by element.
#[cfg(test)]
fn format_pattern(dt: &NetDateTime, chars: &[char]) -> Result<String, DateError> {
    let ticks = dt.ticks;
    let naive = dt.naive();
    let (year, month, day) = ymd(ticks);
    let (hour, minute, second) = (
        i64::from(naive.hour()),
        i64::from(naive.minute()),
        i64::from(naive.second()),
    );
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let mut len = 1;
        while i + len < chars.len() && chars[i + len] == ch {
            len += 1;
        }
        match ch {
            'g' => out.push_str("A.D."),
            'h' => {
                let h = hour % 12;
                push_digits(&mut out, if h == 0 { 12 } else { h }, len.min(2));
            }
            'H' => push_digits(&mut out, hour, len.min(2)),
            'm' => push_digits(&mut out, minute, len.min(2)),
            's' => push_digits(&mut out, second, len.min(2)),
            'f' | 'F' => {
                if len > 7 {
                    return Err(invalid_format());
                }
                let fraction = (ticks % TICKS_PER_SECOND) / 10_i64.pow(7 - len as u32);
                if ch == 'f' {
                    push_digits(&mut out, fraction, len);
                } else if fraction != 0 {
                    let digits = format!("{fraction:0len$}");
                    out.push_str(digits.trim_end_matches('0'));
                } else if out.ends_with('.') {
                    out.pop();
                }
            }
            't' => {
                let mark = if hour < 12 { "AM" } else { "PM" };
                out.push_str(if len == 1 { &mark[..1] } else { mark });
            }
            'd' => match len {
                1 | 2 => push_digits(&mut out, i64::from(day), len),
                3 => out.push_str(ABBREVIATED_DAY_NAMES[dt.day_of_week() as usize]),
                _ => out.push_str(DAY_NAMES[dt.day_of_week() as usize]),
            },
            'M' => match len {
                1 | 2 => push_digits(&mut out, i64::from(month), len),
                3 => out.push_str(ABBREVIATED_MONTH_NAMES[month as usize - 1]),
                _ => out.push_str(MONTH_NAMES[month as usize - 1]),
            },
            'y' => {
                if len <= 2 {
                    push_digits(&mut out, i64::from(year % 100), len);
                } else {
                    push_digits(&mut out, i64::from(year), len);
                }
            }
            'z' => {
                // A UTC value has no offset; any other has the machine's.
                let offset = match dt.kind {
                    DateTimeKind::Utc => 0,
                    _ => i64::from(dt.local_offset.local_minus_utc()),
                };
                push_offset(&mut out, offset, len);
            }
            'K' => {
                match dt.kind {
                    DateTimeKind::Unspecified => {}
                    DateTimeKind::Utc => out.push('Z'),
                    DateTimeKind::Local => {
                        push_offset(&mut out, i64::from(dt.local_offset.local_minus_utc()), 3)
                    }
                }
                len = 1;
            }
            '\'' | '"' => {
                let (text, taken) = parse_quote_string(chars, i).ok_or_else(|| {
                    DateError::format(format!(
                        "Cannot find a matching quote character for the character '{ch}'."
                    ))
                })?;
                out.push_str(&text);
                len = taken;
            }
            '%' => {
                // "%z": the next character as a pattern of its own.
                let next = chars
                    .get(i + 1)
                    .copied()
                    .filter(|c| *c != '%')
                    .ok_or_else(invalid_format)?;
                out.push_str(&format_pattern(dt, &[next])?);
                len = 2;
            }
            '\\' => {
                let next = chars.get(i + 1).copied().ok_or_else(invalid_format)?;
                out.push(next);
                len = 2;
            }
            _ => {
                // Literals, ':' and '/' (the invariant separators) included.
                out.push(ch);
                len = 1;
            }
        }
        i += len;
    }
    Ok(out)
}

/// `z`: signed whole hours; `zz`: two digits; `zzz`: hours and minutes.
#[cfg(test)]
fn push_offset(out: &mut String, offset_seconds: i64, len: usize) {
    out.push(if offset_seconds >= 0 { '+' } else { '-' });
    let abs = offset_seconds.abs();
    let (hours, minutes) = (abs / 3600, abs % 3600 / 60);
    if len <= 1 {
        out.push_str(&hours.to_string());
    } else {
        push_digits(out, hours, 2);
        if len >= 3 {
            out.push(':');
            push_digits(out, minutes, 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc1123z_is_the_formatters_text() {
        let offsets = [3600, -5 * 3600 - 1800, 0, 13 * 3600];
        let days = [(1, 1, 1), (999, 2, 28), (2026, 12, 2), (9999, 12, 31)];
        for (y, m, d) in days {
            let naive = chrono::NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(7, 5, 9)
                .unwrap();
            for offset in offsets {
                for kind in [DateTimeKind::Utc, DateTimeKind::Local, DateTimeKind::Unspecified] {
                    let dt =
                        NetDateTime::from_naive(naive, kind, FixedOffset::east_opt(offset).unwrap()).unwrap();
                    assert_eq!(
                        dt.rfc1123z(),
                        dt.format(RFC1123Z_PATTERN).unwrap(),
                        "{naive} {kind:?} {offset}"
                    );
                }
            }
        }
    }

    /// The clock the tests run at: 2026-12-02 20:53:41 in UTC+1.
    fn now() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-12-02T20:53:41+01:00").expect("valid date")
    }

    fn at(offset_hours: i32) -> DateTime<FixedOffset> {
        now().with_timezone(&FixedOffset::east_opt(offset_hours * 3600).expect("valid offset"))
    }

    fn naive(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").expect("valid date")
    }

    /// The kind, the value and the RFC 1123 text, as the differential
    /// runs against Prowlarr printed them.
    fn show(r: Result<NetDateTime, DateError>) -> String {
        match r {
            Ok(d) => format!(
                "{:?} {} | {}",
                d.kind(),
                d.format("yyyy-MM-dd HH:mm:ss").expect("valid format"),
                d.rfc1123z()
            ),
            Err(e) => format!("ERR {}: {}", e.exception, e.message),
        }
    }

    // DateTimeUtilFixture.should_format_date_invariant
    #[test]
    fn formats_date_invariant() {
        let local_now = NetDateTime::now(now());
        let text = local_now.format("yyyy-MM-dd HH:mm:ss").expect("valid format");
        let parsed = from_unknown(&text, None, now()).expect("a date");
        assert_eq!(
            parsed.rfc1123z(),
            local_now
                .format("ddd, dd MMM yyyy HH':'mm':'ss z")
                .expect("valid format")
        );
        assert_eq!(parsed.rfc1123z(), "Wed, 02 Dec 2026 20:53:41 +1");
    }

    // DateTimeUtilFixture.parse_datetime_golang
    #[test]
    fn parses_golang_layouts() {
        for (input, layout, standard, expected) in [
            (
                "2022-08-08 02:07:39 -02:00",
                "2006-01-02 15:04:05 -07:00",
                "yyyy-MM-dd HH:mm:ss zzz",
                "2022-08-08 04:07:39 +00:00",
            ),
            (
                "2022-08-08 02:07:39 -02:00",
                "yyyy-MM-dd HH:mm:ss zzz",
                "yyyy-MM-dd HH:mm:ss zzz",
                "2022-08-08 04:07:39 +00:00",
            ),
            (
                "2022-08-08 -02:00",
                "2006-01-02 -07:00",
                "yyyy-MM-dd zzz",
                "2022-08-08 +00:00",
            ),
            (
                "2022-08-08 -02:00",
                "yyyy-MM-dd zzz",
                "yyyy-MM-dd zzz",
                "2022-08-08 +00:00",
            ),
            (
                "02:07:39 -02:00",
                "15:04:05 -07:00",
                "HH:mm:ss zzz",
                "04:07:39 +00:00",
            ),
            (
                "02:07:39 -02:00",
                "HH:mm:ss zzz",
                "HH:mm:ss zzz",
                "04:07:39 +00:00",
            ),
            ("-02:00", "zzz", "zzz", "+00:00"),
            ("-02:00", "-07:00", "zzz", "+00:00"),
        ] {
            for offset in [-5, 0, 1, 5] {
                let parsed = parse_date_time_golang(input, layout, at(offset)).expect("a date");
                assert_eq!(
                    parsed.to_universal_time().format(standard).as_deref(),
                    Ok(expected),
                    "{input} {layout}"
                );
            }
        }
    }

    // The same layouts, as Prowlarr 3.1.0 parsed them in UTC+1.
    #[test]
    fn parses_golang_layouts_like_prowlarr() {
        for (input, layout, expected) in [
            ("2022-08-08 02:07:39 -02:00", "2006-01-02 15:04:05 -07:00", "Local 2022-08-08 05:07:39 | Mon, 08 Aug 2022 05:07:39 +1"),
            ("Thu, 05 Jan 2023 09:07:03 -0700", "Mon, 02 Jan 2006 15:04:05 -0700", "Local 2023-01-05 17:07:03 | Thu, 05 Jan 2023 17:07:03 +1"),
            ("05/01/23 9:07 PM -07:00", "02/01/06 3:04 PM -07:00", "Local 2023-01-06 05:07:00 | Fri, 06 Jan 2023 05:07:00 +1"),
            ("2023-01-05T09:07:03Z", "2006-01-02T15:04:05Z", "Local 2023-01-05 10:07:03 | Thu, 05 Jan 2023 10:07:03 +1"),
            ("Thursday, January 5, 2023", "Monday, January 2, 2006", "Unspecified 2023-01-05 00:00:00 | Thu, 05 Jan 2023 00:00:00 +1"),
            (
                "2023-01-05T09:07:03Z",
                "2006-01-02T15:04:05Z07:00",
                "ERR NzbDrone.Core.Parser.InvalidDateException: Error while parsing DateTime \"2023-01-05T09:07:03Z\", \
                 using layout \"2006-01-02T15:04:05Z07:00\" (yyyy-MM-ddTHH:mm:ss'Z'zzz): String '2023-01-05T09:07:03Z' \
                 was not recognized as a valid DateTime.",
            ),
            (
                "2023-01-05 09:07:03.123",
                "2006-01-02 15:04:05.000",
                "ERR NzbDrone.Core.Parser.InvalidDateException: Error while parsing DateTime \"2023-01-05 09:07:03.123\", \
                 using layout \"2006-01-02 15:04:05.000\" (yyyy-MM-dd HH:mm:ssfff): String '2023-01-05 09:07:03.123' \
                 was not recognized as a valid DateTime.",
            ),
            (
                "MST",
                "MST",
                "ERR NzbDrone.Core.Parser.InvalidDateException: Error while parsing DateTime \"MST\", using layout \
                 \"MST\" (MST): String 'MST' was not recognized as a valid DateTime.",
            ),
            (
                "x{y",
                "2006",
                "ERR System.FormatException: Input string was not in a correct format. Failure to parse near offset 32. \
                 Expected an ASCII digit.",
            ),
            ("x", "H", "ERR System.FormatException: Input string was not in a correct format."),
        ] {
            assert_eq!(show(parse_date_time_golang(input, layout, now())), expected, "{input} {layout}");
        }
        let dateparse_error = parse_date_time_golang("MST", "MST", now()).unwrap_err();
        assert!(dateparse_error.is_invalid_date());
        assert!(!parse_date_time_golang("x{y", "2006", now())
            .unwrap_err()
            .is_invalid_date());
    }

    #[test]
    fn converts_golang_layouts() {
        for (layout, format) in [
            ("2006-01-02 15:04:05", "yyyy-MM-dd HH:mm:ss"),
            ("Jan 2, 2006", "MMM d, yyyy"),
            ("02/01/06 3:04 PM -0700", "dd/MM/yy h:mm tt zz00"),
            (
                "Mon, 02 Jan 2006 15:04:05 -07:00",
                "ddd, dd MMM yyyy HH:mm:ss zzz",
            ),
            ("Monday, January 2, 2006", "dddd, MMMM d, yyyy"),
            ("2006-01-02T15:04:05Z07:00", "yyyy-MM-ddTHH:mm:ss'Z'zzz"),
            ("2006-01-02 15:04:05.000", "yyyy-MM-dd HH:mm:ssfff"),
            ("MST", "MST"),
        ] {
            assert_eq!(golang_layout_to_net(layout), format, "{layout}");
        }
    }

    /// Every `dateparse`/`timeparse` layout of the bundled definitions.
    const DEFINITION_LAYOUTS: [&str; LAYOUT_82] = [
        "/yyyy/MM/dd zzz",
        "HH:mm d-MMM-yy",
        "HH:mm dd-MM-yyyy",
        "HH:mm dd-MMM-yyyy zzz",
        "HH:mm dd/MM/yyyy zzz",
        "HH:mm zzz",
        "HH:mm:ss  dd/MM/yyyy",
        "HH:mm:ssdd MMM yyyy",
        "HH:mm:ssyyyy-MM-dd zzz",
        "HH:mmd-MMM-yy zzz",
        "HH:mm·d-MMM-yy zzz",
        "MM.dd",
        "MM/dd HH:mm",
        "MM/dd/yyyy HH:mm:ss zzz",
        "MMM d yyyy - h:mmtt zzz",
        "MMM d yyyy hh:mm tt",
        "MMM d yyyy hh:mm tt zzz",
        "MMM d yyyy, HH:mm zzz",
        "MMM d yyyyh:mm tt",
        "MMM d, yyyy zzz",
        "MMM d, yyyy, h tt zzz",
        "MMM d, yyyy, h:mm tt zzz",
        "MMM dd yyyy, HH:mm",
        "MMM dd yyyy, HH:mm zzz",
        "MMM dd, yyyy",
        "MMM. d yy",
        "MMMM dd yyyy HH:mm:ss",
        "d MMM yy",
        "d MMM yy HH:mm:ss zzz",
        "d MMM yy zzz",
        "d MMM yyyy  HH:mm",
        "d MMMM yyyy HH:mm:ss zzz",
        "d-MM-yyyy HH:mm",
        "d-MM-yyyy, HH:mm zzz",
        "d.M.yyyy  HH:mm zzz",
        "d.MM.yyyy HH:mm zzz",
        "d.MMMyyyyHH:mm",
        "d/M/yyyy HH:mm zzz",
        "d/MM/yy zzz",
        "dd MMM yy HH:mm:ss zzz",
        "dd MMM yy zzz",
        "dd MMM yyyy HH:mm:ss",
        "dd MMM yyyy zzz",
        "dd MMM yyyy, HH:mm",
        "dd MMM yyyy, HH:mm zzz",
        "dd-MM-yyHH:mm",
        "dd-MM-yyyy HH:mm",
        "dd-MM-yyyy HH:mm zzz",
        "dd-MM-yyyy HH:mm:ss zzz",
        "dd-MM-yyyyHH:mm:ss",
        "dd-MM-yyyyHH:mm:ss zzz",
        "dd.MM.yyyy",
        "dd.MM.yyyy HH:mm",
        "dd.MM.yyyy HH:mm zzz",
        "dd.MM.yyyy HH:mm:ss",
        "dd.MM.yyyy HH:mm:ss zzz",
        "dd.MM.yyyyHH:mm",
        "dd/MM/yy HH:mm zzz",
        "dd/MM/yyyy",
        "dd/MM/yyyy HH:mm zzz",
        "dd/MM/yyyy HH:mm:ss zzz",
        "dd/MM/yyyy zzz",
        "dd_MM_yyyy zzz",
        "ddd, dd MMM yyyy HH:mm:ss zzz",
        "dddd dd MMM yyyy",
        "dddd, d. MMM, yyyy zzz",
        "htt MMM. d",
        "yy-MM-dd hh:mm:ss tt",
        "yy/MM/dd",
        "yyMMdd HH:mm:ss",
        "yyyy-MM-dd",
        "yyyy-MM-dd HH:mm",
        "yyyy-MM-dd HH:mm zzz",
        "yyyy-MM-dd HH:mm:ss",
        "yyyy-MM-dd HH:mm:ss zzz",
        "yyyy-MM-dd zzz",
        "yyyy-MM-ddHH:mm zzz",
        "yyyy-MM-ddHH:mm:ss",
        "yyyy-MM-ddHH:mm:ss zzz",
        "yyyy-MM-ddHH:mm:sszzz",
        "yyyy/MM/dd HH:mm zzz",
        "yyyy/MM/dd zzz",
    ];
    const LAYOUT_82: usize = 82;

    // Each layout parses a date written with it, back to the same text.
    #[test]
    fn parses_every_definition_layout() {
        for offset in [-5, 0, 2] {
            let tz = FixedOffset::east_opt(offset * 3600).expect("valid offset");
            for value in [
                "2023-01-05 09:07:03",
                "2022-11-23 22:45:59",
                "1999-12-31 12:00:00",
            ] {
                let dt = NetDateTime::from_naive(naive(value), DateTimeKind::Local, tz).expect("in range");
                for layout in DEFINITION_LAYOUTS {
                    let sample = dt.format(layout).expect("valid format");
                    let parsed = parse_date_time_golang(&sample, layout, at(offset))
                        .unwrap_or_else(|e| panic!("{layout} {sample}: {e}"));
                    assert_eq!(parsed.format(layout).as_deref(), Ok(sample.as_str()), "{layout}");
                }
            }
        }
    }

    // DateTimeRoutinesFixture.should_parse_date
    #[test]
    fn parses_fuzzy_dates() {
        let this_year = |rest: &str| format!("2026-{rest}");
        let today = |time: &str| format!("2026-12-02 {time}");
        for (input, expected) in [
            ("Member since:  \t10-Feb-2008", "2008-02-10 00:00:00".to_string()),
            (
                "Last Update: 18:16 11 Feb '08 ",
                "2008-02-11 18:16:00".to_string(),
            ),
            (
                "date\tTue, Feb 10, 2008 at 11:06 AM",
                "2008-02-10 11:06:00".to_string(),
            ),
            ("see at 12/31/2007 14:16:32", "2007-12-31 14:16:32".to_string()),
            (
                "sack finish 14:16:32 November 15 2008, 1-144 app",
                "2008-11-15 14:16:32".to_string(),
            ),
            (
                "Genesis Message - Wed 04 Feb 08 - 19:40",
                "2008-02-04 19:40:00".to_string(),
            ),
            ("The day 07/31/07 14:16:32 is ", "2007-07-31 14:16:32".to_string()),
            (
                "Shipping is on us until December 24, 2008 within the U.S. ",
                "2008-12-24 00:00:00".to_string(),
            ),
            (" 2008 within the U.S. at 14:16:32", today("14:16:32")),
            (
                "5th November, 1994, 8:15:30 pm",
                "1994-11-05 20:15:30".to_string(),
            ),
            ("7 boxes January 31 , 14:16:32.", this_year("01-31 14:16:32")),
            (
                "the blue sky of Sept  30th  2008 14:16:32",
                "2008-09-30 14:16:32".to_string(),
            ),
            (
                " e.g. 1997-07-16T19:20:30+01:00",
                "1997-07-16 19:20:30".to_string(),
            ),
            (
                "Apr 1st, 2008 14:16:32 tufa 6767",
                "2008-04-01 14:16:32".to_string(),
            ),
            ("wait for 07/31/07 14:16:32", "2007-07-31 14:16:32".to_string()),
            (
                "later 12.31.08 and before 1.01.09",
                "2008-12-31 00:00:00".to_string(),
            ),
            (
                "Expires: Sept  30th  2008 14:16:32",
                "2008-09-30 14:16:32".to_string(),
            ),
            (
                "Offer expires Apr 1st, 2007, 14:16:32",
                "2007-04-01 14:16:32".to_string(),
            ),
            ("Expires  14:16:32 January 31.", this_year("01-31 14:16:32")),
            ("Expires  14:16:32 January 31-st.", this_year("01-31 14:16:32")),
            ("Expires 23rd January 2010.", "2010-01-23 00:00:00".to_string()),
            ("Expires January 22nd, 2010.", "2010-01-22 00:00:00".to_string()),
            ("Expires DEC 22, 2010.", "2010-12-22 00:00:00".to_string()),
            (
                "Version: 1.0.0.692 6/1/2010 2:28:04 AM ",
                "2010-06-01 02:28:04".to_string(),
            ),
            (
                "Version: 1.0.0.692 04/21/11 12:30am ",
                "2011-04-21 00:30:00".to_string(),
            ),
            (
                "Version: 1.0.0.692 04/21/11 12:30pm ",
                "2011-04-21 12:30:00".to_string(),
            ),
            (
                "Version: Thu Aug 06 22:32:15 MDT 2009 ",
                "2009-08-06 22:32:15".to_string(),
            ),
        ] {
            let parsed = from_fuzzy_time(input, None, now()).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(parsed.naive(), naive(&expected), "{input}");
        }
    }

    // As Prowlarr 3.1.0 read these, in UTC+1 at the tests' clock.
    #[test]
    fn reads_unknown_dates_like_prowlarr() {
        for (input, expected) in [
            ("Mon, 06 Jan 2020 10:00:00 +2", "Local 2020-01-06 09:00:00 | Mon, 06 Jan 2020 09:00:00 +1"),
            ("2021-03-04T05:06:07Z", "Unspecified 2021-03-04 05:06:00 | Thu, 04 Mar 2021 05:06:00 +1"),
            ("2021-03-04 05:06:07 -0330", "Unspecified 2021-03-04 05:06:07 | Thu, 04 Mar 2021 05:06:07 +1"),
            ("Jan 5, 2020", "Unspecified 2020-01-05 00:00:00 | Sun, 05 Jan 2020 00:00:00 +1"),
            ("05/01/2020", "Unspecified 2020-05-01 00:00:00 | Fri, 01 May 2020 00:00:00 +1"),
            ("5 Jan 2020 10:30", "Unspecified 2020-01-05 10:30:00 | Sun, 05 Jan 2020 10:30:00 +1"),
            ("Thu Aug 06 22:32:15 MDT 2009", "Unspecified 2009-08-06 22:32:15 | Thu, 06 Aug 2009 22:32:15 +1"),
            ("2023-01-05", "Unspecified 2023-01-05 00:00:00 | Thu, 05 Jan 2023 00:00:00 +1"),
            ("1577836800", "Local 2020-01-01 01:00:00 | Wed, 01 Jan 2020 01:00:00 +1"),
            // The clock: "now" is UTC, which formats with +0.
            ("just now", "Utc 2026-12-02 19:53:41 | Wed, 02 Dec 2026 19:53:41 +0"),
            ("2 hours ago", "Local 2026-12-02 18:53:41 | Wed, 02 Dec 2026 18:53:41 +1"),
            ("1 day, 3 hours ago", "Local 2026-12-01 17:53:41 | Tue, 01 Dec 2026 17:53:41 +1"),
            ("1.5 weeks ago", "Local 2026-11-22 08:53:41 | Sun, 22 Nov 2026 08:53:41 +1"),
            // Today and its kin take the UTC date.
            ("Today, 10:30", "Unspecified 2026-12-02 10:30:00 | Wed, 02 Dec 2026 10:30:00 +1"),
            ("yesterday at 5:23 PM", "Unspecified 2026-12-01 17:23:00 | Tue, 01 Dec 2026 17:23:00 +1"),
            ("Tomorrow", "Unspecified 2026-12-03 00:00:00 | Thu, 03 Dec 2026 00:00:00 +1"),
            ("Yesterday 10.30", "Unspecified 2026-12-01 00:00:00 | Tue, 01 Dec 2026 00:00:00 +1"),
            ("Saturday at 14:22", "Unspecified 2026-11-28 14:22:00 | Sat, 28 Nov 2026 14:22:00 +1"),
            ("Wednesday at 14:22", "Unspecified 2026-12-02 14:22:00 | Wed, 02 Dec 2026 14:22:00 +1"),
            // A missing year is this year.
            ("12-25 10:30", "Unspecified 2026-12-25 10:30:00 | Fri, 25 Dec 2026 10:30:00 +1"),
            ("1 Jan 10:30", "Unspecified 2026-01-01 10:30:00 | Thu, 01 Jan 2026 10:30:00 +1"),
            (
                "JUL 4 2020",
                "ERR NzbDrone.Core.Parser.InvalidDateException: DateTime parsing failed for \"JUL 4 2020\": \
                 NzbDrone.Core.Parser.InvalidDateException: FromFuzzyTime parsing failed for string JUL 4 2020",
            ),
            (
                "Dec 31, 9999 23:30:00 +02:00",
                "ERR NzbDrone.Core.Parser.InvalidDateException: DateTime parsing failed for \"Dec 31, 9999 23:30:00 \
                 +02:00\": System.ArgumentOutOfRangeException: The added or subtracted value results in an \
                 un-representable DateTime. (Parameter 't')",
            ),
            (
                "3 foos ago",
                "ERR NzbDrone.Core.Parser.InvalidDateException: DateTime parsing failed for \"3 foos ago\": \
                 NzbDrone.Core.Parser.InvalidDateException: TimeAgo parsing failed, unknown unit: foos",
            ),
            (
                "  blah ",
                "ERR NzbDrone.Core.Parser.InvalidDateException: DateTime parsing failed for \"blah\": \
                 NzbDrone.Core.Parser.InvalidDateException: FromFuzzyTime parsing failed for string blah",
            ),
            // The message shows the text with the year added.
            (
                "13-45",
                "ERR NzbDrone.Core.Parser.InvalidDateException: DateTime parsing failed for \"2026-13-45\": \
                 NzbDrone.Core.Parser.InvalidDateException: FromFuzzyTime parsing failed for string 2026-13-45",
            ),
        ] {
            assert_eq!(show(from_unknown(input, None, now())), expected, "{input}");
        }
        assert_eq!(
            show(from_unknown("05/01/2020", Some("UK"), now())),
            "Unspecified 2020-01-05 00:00:00 | Sun, 05 Jan 2020 00:00:00 +1"
        );
    }

    #[test]
    fn reads_time_ago() {
        assert_eq!(
            show(from_time_ago("1h30m", now())),
            "Local 2026-12-02 19:23:41 | Wed, 02 Dec 2026 19:23:41 +1"
        );
        assert_eq!(
            show(from_time_ago("Unknown", now())),
            "Local 2026-12-02 20:53:41 | Wed, 02 Dec 2026 20:53:41 +1"
        );
        assert_eq!(
            show(from_time_ago("3 foos", now())),
            "ERR NzbDrone.Core.Parser.InvalidDateException: TimeAgo parsing failed, unknown unit: foos"
        );
        assert_eq!(
            // "12.3" days, in single precision: a little more than 12.3.
            show(from_time_ago("1.2.3 days", now())),
            "Local 2026-11-20 13:41:40 | Fri, 20 Nov 2026 13:41:40 +1"
        );
    }

    #[test]
    fn formats_rfc1123z() {
        let dt = naive("2023-01-05 09:07:03");
        for (kind, offset, expected) in [
            (DateTimeKind::Local, 3600, "Thu, 05 Jan 2023 09:07:03 +1"),
            (
                DateTimeKind::Unspecified,
                -5 * 3600,
                "Thu, 05 Jan 2023 09:07:03 -5",
            ),
            (DateTimeKind::Unspecified, 19800, "Thu, 05 Jan 2023 09:07:03 +5"),
            (DateTimeKind::Utc, 3600, "Thu, 05 Jan 2023 09:07:03 +0"),
            (DateTimeKind::Local, -1800, "Thu, 05 Jan 2023 09:07:03 -0"),
        ] {
            let value =
                NetDateTime::from_naive(dt, kind, FixedOffset::east_opt(offset).expect("valid offset"))
                    .expect("in range");
            assert_eq!(rfc1123z(&value), expected);
        }
    }

    #[test]
    fn parse_exact_follows_dotnet() {
        let ok = |s: &str, f: &str| show(parse_exact(s, f, now()));
        assert_eq!(
            ok("50-01-01", "yy-MM-dd"),
            "Unspecified 1950-01-01 00:00:00 | Sun, 01 Jan 1950 00:00:00 +1"
        );
        assert_eq!(
            ok("49-01-01", "yy-MM-dd"),
            "Unspecified 2049-01-01 00:00:00 | Fri, 01 Jan 2049 00:00:00 +1"
        );
        assert_eq!(
            ok("2023", "yyyy.FF"),
            "Unspecified 2023-01-01 00:00:00 | Sun, 01 Jan 2023 00:00:00 +1"
        );
        assert!(parse_exact("2023", "yyyy.F", now()).is_err());
        assert_eq!(
            ok("Fri 2023-01-05", "ddd yyyy-MM-dd"),
            "ERR System.FormatException: String 'Fri 2023-01-05' was not recognized as a valid DateTime because the \
             day of week was incorrect."
        );
        assert_eq!(
            ok("2023 2024", "yyyy yyyy"),
            "ERR System.FormatException: DateTime pattern 'y' appears more than once with different values."
        );
        assert_eq!(
            ok("2023-01-05 +15:00", "yyyy-MM-dd zzz"),
            "ERR System.FormatException: The time zone offset of string '2023-01-05 +15:00' must be within plus or \
             minus 14 hours."
        );
        assert_eq!(
            ok("2023-02-30", "yyyy-MM-dd"),
            "ERR System.FormatException: The DateTime represented by the string '2023-02-30' is not supported in \
             calendar 'System.Globalization.GregorianCalendar'."
        );
        assert_eq!(
            ok("09:07", "t"),
            "Unspecified 2026-12-02 09:07:00 | Wed, 02 Dec 2026 09:07:00 +1"
        );
        assert_eq!(
            ok("2023-01-05Z", "yyyy-MM-ddK"),
            "Local 2023-01-05 01:00:00 | Thu, 05 Jan 2023 01:00:00 +1"
        );
        assert_eq!(
            ok("2023 9 PM", "yyyy h tt"),
            "Unspecified 2023-01-01 21:00:00 | Sun, 01 Jan 2023 21:00:00 +1"
        );
        assert!(parse_exact("2023 13 PM", "yyyy hh tt", now()).is_err());
    }
}
