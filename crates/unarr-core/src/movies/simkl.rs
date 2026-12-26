//! What Radarr's Simkl list has of its own: the movies its `SimklParser`
//! reads. The requests, the sign-in and the token are Sonarr's
//! (`importlists::simkl`, with [`simkl::RADARR`]).

use serde_json::Value;

use crate::importlists::simkl::{self, Failure, Settings};
use crate::metadata::Upstreams;

/// A movie as the list names it (`ImportListMovie`), before it is mapped
/// to TMDB.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListMovie {
    pub title: String,
    pub imdb_id: Option<String>,
    pub tmdb_id: i64,
}

/// An id as Simkl sends it: a string, sometimes a number.
fn id_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `int.TryParse`: 0 when it is not a 32-bit number.
fn id_number(v: &Value) -> i64 {
    id_text(v)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map_or(0, i64::from)
}

/// Radarr's `SimklParser.ParseResponse`, then `IsValidItem`: the anime
/// entries first (films only, and only with a TMDB id), then the movies.
pub fn parse(body: &[u8]) -> Result<Vec<ListMovie>, String> {
    let json: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let mut movies = Vec::new();
    for entry in simkl::entries(&json, "anime")? {
        let show = &entry["show"];
        let tmdb_id = id_number(&show["ids"]["tmdb"]);
        let film = entry["anime_type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("movie"));
        if tmdb_id > 0 && film {
            movies.push(ListMovie {
                title: show["title"].as_str().unwrap_or("").to_string(),
                imdb_id: id_text(&show["ids"]["imdb"]),
                tmdb_id,
            });
        } else {
            tracing::warn!(
                "Skipping info grabbing for '{}' because it is an unsupported content type.",
                show["title"].as_str().unwrap_or("")
            );
        }
    }
    for entry in simkl::entries(&json, "movies")? {
        let movie = &entry["movie"];
        movies.push(ListMovie {
            title: movie["title"].as_str().unwrap_or("").to_string(),
            tmdb_id: id_number(&movie["ids"]["tmdb"]),
            imdb_id: id_text(&movie["ids"]["imdb"]),
        });
    }
    movies.retain(|m| {
        !(m.title.trim().is_empty()
            && m.imdb_id.as_deref().is_none_or(|s| s.trim().is_empty())
            && m.tmdb_id == 0)
    });
    Ok(movies)
}

/// The list as Simkl has it now.
pub async fn fetch_items(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    settings: &Settings,
) -> Result<Vec<ListMovie>, Failure> {
    let body = simkl::get(client, upstreams, settings, &settings.list_url()).await?;
    parse(&body).map_err(|message| Failure {
        message,
        minimum_back_off: chrono::Duration::zero(),
        connection: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_parser_keeps_films_and_reads_ids_leniently() {
        let body = br#"{
            "anime": [
                {"show": {"title": "A film", "ids": {"tmdb": "10", "imdb": "tt1"}}, "anime_type": "movie"},
                {"show": {"title": "A series", "ids": {"tmdb": "11"}}, "anime_type": "tv"},
                {"show": {"title": "No id", "ids": {}}, "anime_type": "movie"}
            ],
            "movies": [
                {"movie": {"title": "B", "ids": {"tmdb": 20, "imdb": "tt2"}}},
                {"movie": {"title": "C", "ids": {"imdb": "tt3"}}},
                {"movie": {"title": "D", "ids": {"tmdb": "not a number"}}},
                {"movie": {"title": "", "ids": {}}}
            ]
        }"#;
        let movies = parse(body).unwrap();
        let seen: Vec<(&str, i64, Option<&str>)> = movies
            .iter()
            .map(|m| (m.title.as_str(), m.tmdb_id, m.imdb_id.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("A film", 10, Some("tt1")),
                ("B", 20, Some("tt2")),
                ("C", 0, Some("tt3")),
                ("D", 0, None)
            ]
        );
        assert_eq!(parse(b"null").unwrap(), Vec::new());
        assert!(parse(b"<html>").is_err());
    }

    #[test]
    fn radarrs_list_asks_for_movies_with_its_own_application() {
        let settings = Settings::for_app(&json!({"listType": 1}), &simkl::RADARR);
        assert_eq!(
            settings.list_url(),
            "https://api.simkl.com/sync/all-items/movies/plantowatch"
        );
        // `MovieType` is Radarr's setting; Sonarr's `showType` is not read.
        let anime = Settings::for_app(
            &json!({"movieType": 1, "showType": 0, "listType": 3}),
            &simkl::RADARR,
        );
        assert_eq!(
            anime.list_url(),
            "https://api.simkl.com/sync/all-items/anime/completed"
        );
    }
}
