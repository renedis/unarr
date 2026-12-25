//! `GET /feed/v3/calendar/Radarr.ics` (`CalendarFeedController`): the
//! movie calendar as iCalendar, for the calendar applications that
//! subscribe to the link the Calendar page hands out. Opened with the API
//! key, in the query or in the header.
//!
//! A movie with a cinema, digital or physical release in the range gets an
//! all-day event for each of the three dates it has, in the range or not,
//! less the kinds of release `releaseTypes` leaves out.
//! The text is written as Radarr 7's library (Ical.Net 5) writes it: lines
//! folded at 75 octets, the release day as both start and end, and the
//! application's own product id. The series feed (`routes::feed`) keeps
//! Sonarr's library, at its pin.

use axum::extract::State;
use axum::http::{header, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, Utc};
use unarr_core::movies::model::{Movie, MovieStatus};
use unarr_core::movies::store as movies;
use unarr_core::store;
use unarr_core::Personality;

use crate::error::ApiResult;
use crate::query::{Binder, Params};
use crate::routes::feed::{escape, local_midnight, stamp};

/// `ProductId` of the calendar, which Ical.Net 5 writes as set.
const PRODUCT_ID: &str = "-//radarr.video//Radarr//EN";

/// A content line, folded as Ical.Net 5 folds it: at most 75 octets a
/// line, the leading space of a continuation included, never inside a
/// character.
fn line(out: &mut String, text: &str) {
    const LIMIT: usize = 75;
    let mut rest = text;
    let mut room = LIMIT;
    loop {
        let mut take = rest.len().min(room);
        while !rest.is_char_boundary(take) {
            take -= 1;
        }
        out.push_str(&rest[..take]);
        out.push_str("\r\n");
        rest = &rest[take..];
        if rest.is_empty() {
            break;
        }
        out.push(' ');
        room = LIMIT - 1;
    }
}
use crate::state::AppState;

const CALENDAR_NAME: &str = "Radarr Movies Calendar";

/// One release of a movie as a `VEVENT`, when the movie has that date.
fn event(
    out: &mut String,
    movie: &Movie,
    date: Option<DateTime<Utc>>,
    kind: &str,
    label: &str,
    now: DateTime<Utc>,
) {
    let Some(date) = date else {
        return;
    };
    let md = &movie.metadata;
    // The day as TMDB gives it, wherever the server is: start and end alike.
    let day = date.date_naive();
    line(out, "BEGIN:VEVENT");
    if let Some(studio) = md.studio.as_deref() {
        line(out, &format!("CATEGORIES:{}", escape(studio)));
    }
    if let Some(overview) = md.overview.as_deref().filter(|o| !o.is_empty()) {
        line(out, &format!("DESCRIPTION:{}", escape(overview)));
    }
    line(out, &format!("DTEND;VALUE=DATE:{}", day.format("%Y%m%d")));
    line(out, &format!("DTSTAMP:{}", stamp(now)));
    line(out, &format!("DTSTART;VALUE=DATE:{}", day.format("%Y%m%d")));
    line(out, "SEQUENCE:0");
    line(
        out,
        if md.status == MovieStatus::Announced {
            "STATUS:TENTATIVE"
        } else {
            "STATUS:CONFIRMED"
        },
    );
    line(
        out,
        &format!("SUMMARY:{}", escape(&format!("{} {label}", md.title))),
    );
    line(out, &format!("UID:Radarr_movie_{}_{kind}", md.id));
    line(out, "END:VEVENT");
}

/// `CalendarReleaseType`.
const RELEASE_TYPES: [&str; 3] = ["cinemaRelease", "digitalRelease", "physicalRelease"];

/// The feed for the movies given, in the order given, with the
/// [`RELEASE_TYPES`] asked for: every one when none is.
pub fn render(found: &[Movie], release_types: &[i64], now: DateTime<Utc>) -> String {
    let wanted = |kind: i64| release_types.is_empty() || release_types.contains(&kind);
    let mut out = String::new();
    line(&mut out, "BEGIN:VCALENDAR");
    line(&mut out, &format!("NAME:{CALENDAR_NAME}"));
    line(&mut out, &format!("PRODID:{PRODUCT_ID}"));
    line(&mut out, "VERSION:2.0");
    line(&mut out, &format!("X-WR-CALNAME:{CALENDAR_NAME}"));
    for movie in found {
        let md = &movie.metadata;
        event(
            &mut out,
            movie,
            md.in_cinemas.filter(|_| wanted(0)),
            "cinemas",
            "(Theatrical Release)",
            now,
        );
        event(
            &mut out,
            movie,
            md.digital_release.filter(|_| wanted(1)),
            "digital",
            "(Digital Release)",
            now,
        );
        event(
            &mut out,
            movie,
            md.physical_release.filter(|_| wanted(2)),
            "physical",
            "(Physical Release)",
            now,
        );
    }
    line(&mut out, "END:VCALENDAR");
    out
}

pub async fn calendar(State(state): State<AppState>, uri: Uri) -> ApiResult<Response> {
    let p = Params::from_uri(&uri);
    let now = state.now();
    let today = local_midnight(now);
    // Numbers no calendar reaches are refused, not computed with.
    let days = |name: &str, default: i64| Duration::try_days(p.i64(name).unwrap_or(default));
    let range = days("pastDays", 7)
        .and_then(|past| today.checked_sub_signed(past))
        .zip(days("futureDays", 28).and_then(|future| today.checked_add_signed(future)));
    let Some((start, end)) = range else {
        return Err(crate::error::ApiError::BadRequest(
            "pastDays and futureDays are out of range".into(),
        ));
    };
    let unmonitored = p.bool("unmonitored", false);
    // A value that is none of them is passed over, as the original's binder
    // does for this controller.
    let release_types = Binder::new(&p, Personality::Radarr).enums("releaseTypes", &RELEASE_TYPES);
    let tags: Vec<String> = p
        .get("tags")
        .unwrap_or("")
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let found = state
        .db()
        .call(move |conn| {
            let all_tags = store::catalog::list_tags(conn)?;
            let tag_ids: Vec<i64> = tags
                .iter()
                .filter_map(|t| {
                    t.parse::<i64>().ok().or_else(|| {
                        all_tags
                            .iter()
                            .find(|x| x.label.eq_ignore_ascii_case(t))
                            .map(|x| x.id)
                    })
                })
                .collect();
            // The range and the monitored flag are the query's.
            let mut found: Vec<Movie> = movies::movies_released_between(conn, start, end, unmonitored)?
                .into_iter()
                .filter(|m| tag_ids.is_empty() || tag_ids.iter().any(|t| m.tags.contains(t)))
                .collect();
            // As they were added.
            found.sort_by_key(|m| (m.added, m.id));
            Ok(found)
        })
        .await?;
    let calendar = render(&found, &release_types, now);
    Ok(([(header::CONTENT_TYPE, "text/calendar")], calendar).into_response())
}

#[cfg(test)]
mod tests {
    use super::{line, render};
    use unarr_core::movies::model::{Movie, MovieMetadata, MovieStatus};

    /// `releaseTypes` leaves out the other releases, none asked for leaves
    /// all three; the day is the one TMDB gives, in any time zone.
    #[test]
    fn only_the_releases_asked_for_are_events() {
        let date = |s: &str| Some(s.parse().unwrap());
        let movie = Movie {
            id: 1,
            metadata: MovieMetadata {
                id: 7,
                tmdb_id: 1,
                imdb_id: None,
                title: "A Movie".into(),
                sort_title: None,
                clean_title: None,
                original_title: None,
                clean_original_title: None,
                original_language_id: 1,
                status: MovieStatus::Released,
                overview: None,
                images: Vec::new(),
                genres: Vec::new(),
                keywords: Vec::new(),
                ratings: serde_json::Value::Null,
                recommendations: Vec::new(),
                runtime: 0,
                in_cinemas: date("2026-10-01T00:00:00Z"),
                physical_release: date("2026-12-01T00:00:00Z"),
                digital_release: date("2026-11-01T23:30:00Z"),
                year: 2026,
                secondary_year: None,
                certification: None,
                youtube_trailer_id: None,
                studio: None,
                website: None,
                popularity: 0.0,
                collection_tmdb_id: 0,
                collection_title: None,
                last_info_sync: None,
            },
            path: String::new(),
            monitored: true,
            quality_profile_id: 1,
            minimum_availability: MovieStatus::Released,
            movie_file_id: 0,
            tags: Vec::new(),
            added: None,
            add_options: None,
            last_search_time: None,
        };
        let days = |types: &[i64]| -> Vec<String> {
            render(std::slice::from_ref(&movie), types, chrono::Utc::now())
                .lines()
                .filter_map(|l| l.strip_prefix("DTSTART;VALUE=DATE:"))
                .map(str::to_string)
                .collect()
        };
        assert_eq!(days(&[]), ["20261001", "20261101", "20261201"]);
        assert_eq!(days(&[1]), ["20261101"]);
        assert_eq!(days(&[0, 2]), ["20261001", "20261201"]);
    }

    /// Ical.Net 5 folds at 75 octets, the continuation's space included,
    /// as the recorded feed shows; a character is never split.
    #[test]
    fn lines_fold_at_75_octets() {
        let mut out = String::new();
        let text = format!("DESCRIPTION:{}", "a".repeat(150));
        line(&mut out, &text);
        let lines: Vec<&str> = out.split("\r\n").filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.iter().map(|l| l.len()).collect::<Vec<_>>(), [75, 75, 14]);
        assert!(lines[1].starts_with(' '));
        let mut out = String::new();
        line(&mut out, &format!("SUMMARY:{}", "é".repeat(40)));
        assert!(out.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(
            out.replace("\r\n ", "").trim_end(),
            format!("SUMMARY:{}", "é".repeat(40))
        );
    }
}
