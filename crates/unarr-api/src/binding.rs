//! What MVC refuses before an action runs, whatever the resource: an id in
//! the path that no action takes, a body that is not JSON or not of the
//! action's type, and an integer its field cannot hold.

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use unarr_core::Personality;

use crate::bodies::{self, Bodies, Refusal};
use crate::error::ApiError;
use crate::http::without_trailing_slash;
use crate::query::{Binder, Params};
use crate::routes::limits;
use crate::state::AppState;

/// The query parameters of the originals' actions that can fail to be read,
/// for the handlers that do not refuse them themselves: the applications
/// (by initial), the method, the path and `name:type` of each. A provider's
/// `forceSave` and `forceTest` are apart ([`query_of`]).
const QUERIES: &[(&str, Method, &str, &str)] = &[
    ("S", Method::GET, "/calendar", "unmonitored:bool includeSeries:bool includeEpisodeFile:bool includeEpisodeImages:bool"),
    ("S", Method::GET, "/config/naming/examples", "Id:int RenameEpisodes:bool ReplaceIllegalCharacters:bool ColonReplacementFormat:int MultiEpisodeStyle:int"),
    ("S", Method::GET, "/episode", "seriesId:int? seasonNumber:int? episodeIds:int[] episodeFileId:int? includeSeries:bool includeEpisodeFile:bool includeImages:bool"),
    ("S", Method::PUT, "/episode/monitor", "includeImages:bool"),
    ("S", Method::GET, "/episodefile", "seriesId:int? episodeFileIds:int[]"),
    ("S", Method::GET, "/history/series", "seriesId:int seasonNumber:int? eventType:event? includeSeries:bool includeEpisode:bool"),
    ("S", Method::GET, "/history/since", "eventType:event? includeSeries:bool includeEpisode:bool"),
    ("S", Method::GET, "/manualimport", "seriesId:int? seasonNumber:int? filterExistingFiles:bool"),
    ("S", Method::GET, "/queue/details", "seriesId:int? episodeIds:int[] includeSeries:bool includeEpisode:bool"),
    ("S", Method::GET, "/release", "seriesId:int? episodeId:int? seasonNumber:int?"),
    ("S", Method::GET, "/rename", "seriesId:int seasonNumber:int?"),
    ("S", Method::GET, "/series", "tvdbId:int? includeSeasonImages:bool"),
    ("S", Method::GET, "/series/{id}", "includeSeasonImages:bool"),
    ("S", Method::PUT, "/series/{id}", "moveFiles:bool"),
    ("S", Method::DELETE, "/series/{id}", "deleteFiles:bool addImportListExclusion:bool"),
    ("R", Method::GET, "/alttitle", "movieId:int? movieMetadataId:int?"),
    ("R", Method::GET, "/blocklist/movie", "movieId:int"),
    ("R", Method::GET, "/calendar", "unmonitored:bool"),
    ("R", Method::GET, "/collection", "tmdbId:int?"),
    ("R", Method::GET, "/config/naming/examples", "Id:int RenameMovies:bool ReplaceIllegalCharacters:bool"),
    ("R", Method::GET, "/credit", "movieId:int? movieMetadataId:int?"),
    ("R", Method::GET, "/extrafile", "movieId:int"),
    ("R", Method::GET, "/history/movie", "movieId:int eventType:event? includeMovie:bool"),
    ("R", Method::GET, "/history/since", "eventType:event? includeMovie:bool"),
    ("R", Method::GET, "/importlist/movie", "includeRecommendations:bool includeTrending:bool includePopular:bool"),
    ("R", Method::GET, "/manualimport", "movieId:int? filterExistingFiles:bool"),
    ("R", Method::GET, "/movie", "tmdbId:int? excludeLocalCovers:bool languageId:int?"),
    ("R", Method::PUT, "/movie/{id}", "moveFiles:bool"),
    ("R", Method::DELETE, "/movie/{id}", "deleteFiles:bool addImportExclusion:bool"),
    ("R", Method::GET, "/movie/lookup/tmdb", "tmdbId:int"),
    ("R", Method::GET, "/moviefile", "movieId:int[] movieFileIds:int[]"),
    ("R", Method::GET, "/queue/details", "movieId:int? includeMovie:bool"),
    ("R", Method::GET, "/release", "movieId:int?"),
    ("R", Method::GET, "/rename", "movieId:int[]"),
    ("L", Method::GET, "/history/artist", "artistId:int"),
    ("L", Method::GET, "/album", "artistId:int? albumIds:int[] includeAllArtistAlbums:bool"),
    ("L", Method::DELETE, "/album/{id}", "deleteFiles:bool addImportListExclusion:bool"),
    ("L", Method::PUT, "/artist/{id}", "moveFiles:bool"),
    ("L", Method::DELETE, "/artist/{id}", "deleteFiles:bool addImportListExclusion:bool"),
    ("L", Method::GET, "/calendar", "unmonitored:bool includeArtist:bool"),
    ("L", Method::GET, "/config/naming/examples", "Id:int RenameTracks:bool ReplaceIllegalCharacters:bool ColonReplacementFormat:int IncludeArtistName:bool IncludeAlbumTitle:bool IncludeQuality:bool ReplaceSpaces:bool"),
    ("L", Method::GET, "/manualimport", "artistId:int? filterExistingFiles:bool replaceExistingFiles:bool"),
    ("L", Method::GET, "/queue/details", "artistId:int? albumIds:int[] includeArtist:bool includeAlbum:bool"),
    ("L", Method::GET, "/release", "albumId:int? artistId:int?"),
    ("L", Method::GET, "/rename", "artistId:int albumId:int?"),
    ("L", Method::GET, "/retag", "artistId:int albumId:int?"),
    ("L", Method::PUT, "/delayprofile/reorder/{id}", "afterId:int?"),
    ("P", Method::GET, "/history/indexer", "indexerId:int eventType:event? limit:int?"),
    ("P", Method::GET, "/history/since", "eventType:event?"),
    ("P", Method::GET, "/indexerstats", "startDate:date? endDate:date?"),
    ("P", Method::GET, "/search", "IndexerIds:int[] Categories:int[] Limit:int? Offset:int?"),
    ("SR", Method::PUT, "/delayprofile/reorder/{id}", "after:int?"),
    ("SRL", Method::DELETE, "/queue/{id}", "removeFromClient:bool blocklist:bool skipRedownload:bool changeCategory:bool"),
    ("SRL", Method::DELETE, "/queue/bulk", "removeFromClient:bool blocklist:bool skipRedownload:bool changeCategory:bool"),
    ("SRLP", Method::GET, "/filesystem", "includeFiles:bool allowFoldersWithoutTrailingSlashes:bool"),
];

/// `NewznabRequest`'s numbers.
pub(crate) const NEWZNAB: &str = "tmdbid:int? limit:int? offset:int? minage:int? maxage:int? minsize:long? maxsize:long? rid:int? tvmazeid:int? traktid:int? tvdbid:int? doubanid:int? season:int? year:int?";

const PROVIDERS: [&str; 7] = [
    "applications",
    "downloadclient",
    "importlist",
    "indexer",
    "indexerproxy",
    "metadata",
    "notification",
];

/// The parameters to check for a request, if any.
fn query_of(personality: Personality, method: &Method, path: &str) -> Option<&'static str> {
    let app = match personality {
        Personality::Sonarr => 'S',
        Personality::Radarr => 'R',
        Personality::Lidarr => 'L',
        Personality::Prowlarr => 'P',
    };
    let path = match path.rsplit_once('/') {
        Some((head, last)) if last.bytes().all(|b| b.is_ascii_digit()) => format!("{head}/{{id}}"),
        _ => path.to_string(),
    };
    let row = QUERIES
        .iter()
        .find(|(apps, m, p, _)| apps.contains(app) && m == method && *p == path);
    if let Some((.., parameters)) = row {
        return Some(parameters);
    }
    let (provider, action) = path[1..].split_once('/').unwrap_or((&path[1..], ""));
    match (method, action) {
        _ if !PROVIDERS.contains(&provider) => None,
        (&Method::POST, "") | (&Method::PUT, "{id}") => Some("forceSave:bool"),
        (&Method::POST, "test") => Some("forceTest:bool"),
        _ => None,
    }
}

/// The names of the event of a history row, by number (`event?`).
fn event_names(personality: Personality) -> &'static [&'static str] {
    match personality {
        Personality::Sonarr => &[
            "unknown",
            "grabbed",
            "seriesFolderImported",
            "downloadFolderImported",
            "downloadFailed",
            "episodeFileDeleted",
            "episodeFileRenamed",
            "downloadIgnored",
        ],
        // Two numbers are no longer used.
        Personality::Radarr => &[
            "unknown",
            "grabbed",
            "2",
            "downloadFolderImported",
            "downloadFailed",
            "5",
            "movieFileDeleted",
            "movieFolderImported",
            "movieFileRenamed",
            "downloadIgnored",
        ],
        Personality::Lidarr => crate::routes::lidarr::activity::EVENT_TYPES,
        Personality::Prowlarr => crate::routes::prowlarr::activity::EVENT_TYPES,
    }
}

fn refused_query(personality: Personality, method: &Method, path: &str, uri: &Uri) -> Option<Response> {
    uri.query()?;
    let parameters = query_of(personality, method, path)?;
    let params = Params::from_uri(uri);
    let mut binder = Binder::new(&params, personality);
    let naming = path == "/config/naming/examples";
    binder.check(parameters, event_names(personality), naming || path == "/search");
    let read = if says_problem(personality, method, path) {
        binder.finish_as(PROBLEM_JSON)
    } else {
        binder.finish()
    };
    read.err().map(IntoResponse::into_response)
}

/// What an action without `[Produces("application/json")]` calls the
/// refusal of a value it cannot read.
pub(crate) const PROBLEM_JSON: &str = "application/problem+json; charset=utf-8";

/// Whether the original's action has no `[Produces]`.
fn says_problem(personality: Personality, method: &Method, path: &str) -> bool {
    match *method {
        Method::GET => match personality {
            Personality::Sonarr => path == "/config/naming/examples",
            Personality::Radarr => path == "/credit",
            Personality::Lidarr => matches!(
                path,
                "/album"
                    | "/config/naming/examples"
                    | "/manualimport"
                    | "/release"
                    | "/rename"
                    | "/retag"
                    | "/track"
                    | "/trackfile"
            ),
            Personality::Prowlarr => false,
        },
        Method::DELETE => true,
        _ => {
            path == "/episode/monitor"
                || path.ends_with("/test")
                || personality != Personality::Radarr && path.starts_with("/delayprofile/reorder/")
        }
    }
}

/// `RestController`: the id of a resource that is saved is the one its body
/// carries, and the path's when that is missing or 0.
pub(crate) fn resource_id(body: &Value, route_id: i64) -> i64 {
    match body["id"].as_i64() {
        Some(id) if id != 0 => id,
        _ => route_id,
    }
}

/// Whether the action reads no body, so that none is looked at.
fn bodiless(method: &Method, path: &str) -> bool {
    match *method {
        Method::POST | Method::PUT => {
            path.ends_with("/testall")
                || path.starts_with("/system/")
                || path.starts_with("/history/failed/")
                || path.starts_with("/delayprofile/reorder/")
                || (path.starts_with("/queue/grab/") && path != "/queue/grab/bulk")
        }
        Method::DELETE => !path.ends_with("/bulk"),
        _ => true,
    }
}

pub(crate) async fn read_body(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let personality = state.personality();
    let method = request.method().clone();
    let path = request.uri().path();
    let path = without_trailing_slash(path.trim_start_matches(personality.api_prefix())).to_ascii_lowercase();
    let refused =
        refused_id(&method, &path).or_else(|| refused_query(personality, &method, &path, request.uri()));
    if let Some(answer) = refused {
        return answer;
    }
    let json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("json"));
    if !json || bodiless(&method, &path) {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let bytes = match to_bytes(body, crate::API_BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };
    let read = if bytes.is_empty() {
        Err(Refusal::empty())
    } else {
        // A byte order mark is passed over.
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let bodies = bodies::of(personality);
        bodies
            .read(method.as_str(), &path, text)
            .unwrap_or_else(|| object(bodies, text))
    };
    let Refusal(member, message) = match read {
        Err(refusal) => refusal,
        Ok(Value::Null) => Refusal::empty(),
        Ok(value) => {
            if let Some(refusal) = limits::missing_column(personality, &path, &value) {
                return refusal.into_response();
            }
            parts.headers.remove(header::CONTENT_LENGTH);
            return next
                .run(Request::from_parts(parts, Body::from(value.to_string())))
                .await;
        }
    };
    let document = match personality {
        Personality::Sonarr => crate::error::BAD_REQUEST_TYPE_RFC7231,
        _ => crate::error::BAD_REQUEST_TYPE_RFC9110,
    };
    let content_type = if bodies::of(personality).plain(method.as_str(), &path) {
        "application/json; charset=utf-8"
    } else {
        PROBLEM_JSON
    };
    crate::error::validation_problem(document, content_type, json!({ member: [message] }))
}

/// The body of an action the table does not have: an object, whose ids and
/// numbers an `int` can hold.
fn object(bodies: &Bodies, text: &[u8]) -> Result<Value, Refusal> {
    let value = bodies.anything(text)?;
    if !value.is_object() && !value.is_null() {
        let message = "The JSON value could not be converted to an object. Path: $ | LineNumber: 0 | BytePositionInLine: 1.";
        return Err(Refusal("$".into(), message.into()));
    }
    match too_large(&value, false, "$".into()) {
        Some(path) => {
            let message = format!("The JSON value could not be converted to System.Int32. Path: {path}.");
            Err(Refusal(path, message))
        }
        None => Ok(value),
    }
}

/// The path of the first number that is too large for the `int` it is by
/// its name.
fn too_large(value: &Value, int: bool, path: String) -> Option<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(i, v)| too_large(v, int, format!("{path}[{i}]"))),
        Value::Object(members) => members.iter().find_map(|(name, v)| {
            let lower = name.to_ascii_lowercase();
            let int = ["id", "ids", "number", "flags"]
                .iter()
                .any(|end| lower.ends_with(end));
            too_large(v, int, format!("{path}.{name}"))
        }),
        // A number above 64 bits is read as a float.
        Value::Number(n) if int => n
            .as_f64()
            .is_some_and(|n| n > f64::from(i32::MAX) || n < f64::from(i32::MIN))
            .then_some(path),
        _ => None,
    }
}

/// `{id:int}` matches no larger number, and `[RestDeleteById]` refuses an
/// id that no row has. The blocklist's and the backups' controllers are not
/// `RestController`s: they do not check it.
fn refused_id(method: &Method, path: &str) -> Option<Response> {
    let (_, last) = path.rsplit_once('/')?;
    let digits = last.strip_prefix('-').unwrap_or(last);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let Ok(id) = last.parse::<i32>() else {
        return Some(StatusCode::NOT_FOUND.into_response());
    };
    let checked =
        *method == Method::DELETE && !path.starts_with("/blocklist/") && !path.starts_with("/system/backup/");
    (checked && id <= 0).then(|| ApiError::BadRequest(format!("{id} is not a valid ID")).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resource_without_an_id_takes_the_paths() {
        assert_eq!(resource_id(&json!({}), 7), 7);
        assert_eq!(resource_id(&json!({"id": 0}), 7), 7);
        assert_eq!(resource_id(&json!({"id": 3}), 7), 3);
    }

    /// A client may still say that what it leaves out is JSON.
    #[test]
    fn an_action_without_a_body_needs_none() {
        for path in [
            "/delayprofile/reorder/1",
            "/history/failed/1",
            "/indexer/testall",
            "/queue/grab/1",
            "/system/restart",
        ] {
            assert!(bodiless(&Method::POST, path), "{path}");
        }
        assert!(!bodiless(&Method::POST, "/queue/grab/bulk") && !bodiless(&Method::POST, "/command"));
    }

    /// By whether the original's action has a `[Produces]`.
    #[test]
    fn a_query_is_refused_in_the_media_type_of_its_action() {
        use Personality::{Lidarr, Prowlarr, Radarr, Sonarr};
        for (personality, method, uri, problem) in [
            (Sonarr, Method::GET, "/series?tvdbId=x", false),
            (Sonarr, Method::GET, "/config/naming/examples?id=x", true),
            (Radarr, Method::GET, "/config/naming/examples?id=x", false),
            (Sonarr, Method::DELETE, "/series/1?deleteFiles=x", true),
            (Sonarr, Method::PUT, "/series/1?moveFiles=x", false),
            (Sonarr, Method::PUT, "/episode/monitor?includeImages=x", true),
            (Sonarr, Method::PUT, "/delayprofile/reorder/1?after=x", true),
            (Radarr, Method::PUT, "/delayprofile/reorder/1?after=x", false),
            (Radarr, Method::GET, "/credit?movieId=x", true),
            (Radarr, Method::GET, "/alttitle?movieId=x", false),
            (Radarr, Method::DELETE, "/queue/bulk?blocklist=x", true),
            (Lidarr, Method::GET, "/album?artistId=x", true),
            (Lidarr, Method::GET, "/manualimport?artistId=x", true),
            (Lidarr, Method::GET, "/history/artist?artistId=x", false),
            (Prowlarr, Method::POST, "/notification/test?forceTest=x", true),
            (Prowlarr, Method::POST, "/notification?forceSave=x", false),
            (Prowlarr, Method::GET, "/search?limit=x", false),
        ] {
            let path = uri.split('?').next().unwrap();
            let answer = refused_query(personality, &method, path, &uri.parse().unwrap()).unwrap();
            assert_eq!(answer.status(), StatusCode::BAD_REQUEST, "{uri}");
            let said = answer.headers()[header::CONTENT_TYPE].to_str().unwrap();
            assert_eq!(said == PROBLEM_JSON, problem, "{personality:?} {uri}: {said}");
        }
    }

    #[test]
    fn an_id_no_action_takes_is_refused() {
        for (method, path, status) in [
            (Method::DELETE, "/tag/0", Some(400)),
            (Method::DELETE, "/tag/-1", Some(400)),
            (Method::DELETE, "/tag/2147483648", Some(404)),
            (Method::DELETE, "/tag/99999999999999999999999", Some(404)),
            (Method::DELETE, "/tag/2147483647", None),
            (Method::DELETE, "/tag/bulk", None),
            (Method::DELETE, "/blocklist/0", None),
            (Method::DELETE, "/system/backup/0", None),
            (Method::GET, "/tag/0", None),
            (Method::GET, "/tag/2147483648", Some(404)),
        ] {
            let answer = refused_id(&method, path).map(|r| r.status().as_u16());
            assert_eq!(answer, status, "{method} {path}");
        }
    }
}
