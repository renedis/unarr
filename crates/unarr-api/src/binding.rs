//! What MVC refuses before an action runs, whatever the resource: an id in
//! the path that no action takes, a body that is not of the action's type,
//! and an integer its field cannot hold.

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use unarr_core::Personality;

use crate::bodies::{self, Refusal};
use crate::error::ApiError;
use crate::http::without_trailing_slash;
use crate::routes::limits;
use crate::state::AppState;

/// Whether the action reads no body, so that none is looked at.
fn bodiless(method: &Method, path: &str) -> bool {
    match *method {
        Method::POST | Method::PUT => {
            path.ends_with("/testall")
                || path.starts_with("/system/")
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
    if let Some(answer) = refused_id(&method, &path) {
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
    let read = match bytes.trim_ascii() {
        b"" => return next.run(Request::from_parts(parts, Body::from(bytes))).await,
        b"null" => Err(Refusal::Member(
            String::new(),
            "A non-empty request body is required.".into(),
        )),
        text => bodies::of(personality)
            .read(method.as_str(), &path, text)
            .unwrap_or_else(|| object(text)),
    };
    let (member, message) = match read {
        // What is not JSON is left to the action, which refuses it.
        Err(Refusal::NotJson) => return next.run(Request::from_parts(parts, Body::from(bytes))).await,
        Err(Refusal::Member(member, message)) => (member, message),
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
        "application/problem+json; charset=utf-8"
    };
    crate::error::validation_problem(document, content_type, json!({ member: [message] }))
}

/// The body of an action the table does not have, `POST /command`, which
/// reads the rest of it as the command's own class: an object, whose ids
/// and numbers an `int` can hold.
fn object(text: &[u8]) -> Result<Value, Refusal> {
    let value = serde_json::from_slice(text).map_err(|_| Refusal::NotJson)?;
    if text[0] != b'{' {
        let message = "The JSON value could not be converted to an object. Path: $ | LineNumber: 0 | BytePositionInLine: 1.";
        return Err(Refusal::Member("$".into(), message.into()));
    }
    match too_large(&value, false, "$".into()) {
        Some(path) => {
            let message = format!("The JSON value could not be converted to System.Int32. Path: {path}.");
            Err(Refusal::Member(path, message))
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
