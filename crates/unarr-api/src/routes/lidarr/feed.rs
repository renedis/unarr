//! `GET /feed/v1/calendar/Lidarr.ics` (`CalendarFeedController`): the
//! albums released in the range as all-day events, written as Lidarr's
//! library (ical.net 4, as Sonarr's) writes them.

use axum::extract::State;
use axum::http::{header, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Local};

use super::library::calendar_albums;
use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::routes::feed::{escape, line, local_midnight, stamp, PRODUCT_ID};
use crate::state::AppState;

const CALENDAR_NAME: &str = "Lidarr Music Schedule";

pub async fn calendar(State(state): State<AppState>, uri: Uri) -> ApiResult<Response> {
    let p = Params::from_uri(&uri);
    let now = state.now();
    let today = local_midnight(now);
    let days = |name: &str, default: i64| Duration::try_days(p.i64(name).unwrap_or(default));
    let range = days("pastDays", 7)
        .and_then(|past| today.checked_sub_signed(past))
        .zip(days("futureDays", 28).and_then(|future| today.checked_add_signed(future)));
    let Some((start, end)) = range else {
        return Err(ApiError::BadRequest(
            "pastDays and futureDays are out of range".into(),
        ));
    };
    let unmonitored = p.bool("unmonitored", false);
    let tags = crate::routes::catalog::tags_asked(&state, &p).await?;
    let rows = state
        .db()
        .call(move |conn| {
            let albums = calendar_albums(
                conn,
                &unarr_core::time::sql_bound(start),
                &unarr_core::time::sql_bound(end),
                unmonitored,
                &tags,
            )?;
            let mut out = Vec::new();
            for b in albums {
                let artist = unarr_core::music::store::get_artist(conn, b.artist_id)?;
                out.push((b, artist.map(|a| a.metadata.name).unwrap_or_default()));
            }
            Ok(out)
        })
        .await?;
    let mut out = String::new();
    line(&mut out, "BEGIN:VCALENDAR");
    line(&mut out, &format!("NAME:{CALENDAR_NAME}"));
    line(&mut out, &format!("PRODID:{PRODUCT_ID}"));
    line(&mut out, "VERSION:2.0");
    line(&mut out, &format!("X-WR-CALNAME:{CALENDAR_NAME}"));
    for (album, artist) in &rows {
        let Some(released) = album
            .release_date
            .as_deref()
            .and_then(unarr_core::time::parse_utc)
        else {
            continue;
        };
        let day = released.with_timezone(&Local).date_naive();
        line(&mut out, "BEGIN:VEVENT");
        let genres: Vec<String> = album
            .genres
            .as_array()
            .map(|g| g.iter().filter_map(|x| x.as_str().map(escape)).collect())
            .unwrap_or_default();
        // ical.net writes each category on a line of its own.
        for genre in &genres {
            line(&mut out, &format!("CATEGORIES:{genre}"));
        }
        line(
            &mut out,
            &format!("DESCRIPTION:{}", escape(album.overview.as_deref().unwrap_or(""))),
        );
        line(
            &mut out,
            &format!("DTEND;VALUE=DATE:{}", (day + Duration::days(1)).format("%Y%m%d")),
        );
        line(&mut out, &format!("DTSTAMP:{}", stamp(now)));
        line(&mut out, &format!("DTSTART;VALUE=DATE:{}", day.format("%Y%m%d")));
        line(&mut out, "SEQUENCE:0");
        line(
            &mut out,
            &format!("SUMMARY:{}", escape(&format!("{artist} - {}", album.title))),
        );
        line(&mut out, &format!("UID:Lidarr_album_{}", album.id));
        line(&mut out, "END:VEVENT");
    }
    line(&mut out, "END:VCALENDAR");
    Ok(([(header::CONTENT_TYPE, "text/calendar")], out).into_response())
}
