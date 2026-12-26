//! The scans that add the missing artists and albums (issue #280), for
//! what `golden-add-missing` does not show: what the metadata server is
//! asked, as the original asks it, and that no file is lost when it does
//! not answer.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::{Db, Personality};

const API_KEY: &str = "0123456789abcdef0123456789abcdef";
const OM: &str = "album/08d8059e-343c-45d0-8755-c45ae721c4ca";
const LIKE_AN_ANIMAL: &str = "album/d1934cfb-0a49-47ea-b6c1-e1af0685b549";
const ALAN_WATTS: &str = "artist/26e149d7-98bb-4d47-aa14-2030b1824376";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn build_state(root: &Path) -> AppState {
    let dir = fixture_dir().join("lidarr");
    let db = Db::open_in_memory_for(Personality::Lidarr).expect("in-memory db");
    unarr_import::lidarr::import(&dir.join("lidarr.db"), &db).expect("import fixture");
    db.call_blocking(|conn| unarr_core::music::defaults::ensure(conn))
        .expect("the start's defaults");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Lidarr.default_port())
        .expect("config.xml");
    let settings = Settings::from_host_config(host, Personality::Lidarr);
    let app_data = root.join("appdata");
    std::fs::create_dir_all(app_data.join("logs")).expect("app data");
    let mut runtime = RuntimeInfo::detect(app_data.clone());
    runtime.media_cover_dir = app_data.join("MediaCover");
    AppState::new(Personality::Lidarr, db, settings, runtime, LogBuffer::new())
}

async fn call(app: &axum::Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("X-Api-Key", API_KEY)
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))));
    let body = match body {
        Some(json) => {
            req = req.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn settle(state: &AppState) {
    let runtime = state.commands().unwrap();
    tokio::time::timeout(Duration::from_secs(60), runtime.wait_idle())
        .await
        .expect("commands finish within a minute");
    tokio::time::timeout(Duration::from_secs(60), runtime.flush_events())
        .await
        .expect("the hub relay catches up");
}

/// The fixture's Lidarr on an empty music folder, against the mock.
struct Library {
    root: PathBuf,
    music: String,
    mock: unarr_mock::Mock,
    state: AppState,
    app: axum::Router,
}

impl Library {
    async fn start(name: &str) -> Library {
        let root = std::env::temp_dir().join(format!("unarr-lidarr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let music = root.join("music");
        std::fs::create_dir_all(&music).unwrap();
        let mock = unarr_mock::Mock::start_with(
            unarr_mock::fixtures_dir(),
            0,
            unarr_mock::MockDirs {
                downloads: None,
                tv: None,
                movies: None,
                music: Some(music.clone()),
            },
        )
        .await
        .expect("a mock on a free port");
        let state = build_state(&root);
        state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&mock.url()));
        let music = music.to_string_lossy().into_owned();
        let base = music.clone();
        state
            .db()
            .call(move |conn| {
                for table in ["root_folders", "artists"] {
                    conn.execute(
                        &format!("UPDATE {table} SET path = ?1 || substr(path, 7) WHERE path LIKE '/music%'"),
                        [&base],
                    )?;
                }
                conn.execute_batch("UPDATE tracks SET track_file_id = 0; DELETE FROM track_files;")?;
                Ok(())
            })
            .await
            .unwrap();
        state.start_runtime().await.expect("the runtime");
        if let Some(watching) = state.commands().unwrap().root_folder_watching() {
            watching.set_debounce(Duration::from_secs(86_400));
        }
        let app = unarr_api::router(state.clone());
        Library {
            root,
            music,
            mock,
            state,
            app,
        }
    }

    /// The clips of `tests/fixtures/music/missing/<clips>` in a folder.
    fn put(&self, clips: &str, folder: &str) {
        let to = Path::new(&self.music).join(folder);
        std::fs::create_dir_all(&to).unwrap();
        for f in std::fs::read_dir(fixture_dir().join("music/missing").join(clips)).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    }

    /// `RescanFolders` of the music folder, adding what is missing: what
    /// the metadata server was asked meanwhile, in order.
    async fn scan(&self, filter: &str) -> Vec<String> {
        let before = self.mock.requests().len();
        let (status, answer) = call(
            &self.app,
            "POST",
            "/api/v1/command",
            Some(
                json!({"name": "RescanFolders", "folders": [self.music], "filter": filter,
                        "addNewArtists": true}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        settle(&self.state).await;
        self.asked(before)
    }

    fn asked(&self, before: usize) -> Vec<String> {
        self.mock.requests()[before..]
            .iter()
            .filter_map(|r| {
                let path = r.path.split_once("api.lidarr.audio/api/v0.4/")?.1;
                let term = |k: &str| r.query.get(k).cloned().unwrap_or_default();
                Some(match path {
                    "search" => format!("search {} / {}", term("artist"), term("query")),
                    _ => path.to_string(),
                })
            })
            .collect()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        self.state
            .db()
            .call(move |conn| Ok(conn.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    async fn unmapped(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM track_files f
              WHERE NOT EXISTS (SELECT 1 FROM tracks t WHERE t.track_file_id = f.id)",
        )
        .await
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_is_asked_as_the_original_asks_it() {
    let library = Library::start("missing-asked").await;
    library.put("om", "Alan Watts/Om");
    library.put("like-an-animal", "The Glove/Like an Animal");
    library.put("there-she-goes", "The La’s/There She Goes");
    library.put("close-to-another", "The Glove/Sessions");

    // A manual import asks for nothing, and adds nothing.
    let artists = library.count("SELECT count(*) FROM artists").await;
    let before = library.mock.requests().len();
    let folder = library.music.replace(' ', "%20");
    let (status, items) = call(
        &library.app,
        "GET",
        &format!("/api/v1/manualimport?folder={folder}&filterExistingFiles=false"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{items}");
    assert_eq!(items.as_array().map(Vec::len), Some(10));
    assert_eq!(library.asked(before), Vec::<String>::new());
    assert_eq!(library.count("SELECT count(*) FROM artists").await, artists);

    // The original's requests, from the recording: each group once, then
    // each artist and album to add; the refresh of the artists follows.
    let asked = library.scan("matched").await;
    assert_eq!(
        asked[..8],
        [
            OM,
            LIKE_AN_ANIMAL,
            "search the la’s / there she goes",
            ALAN_WATTS,
            OM,
            LIKE_AN_ANIMAL,
            "artist/ff3e88b3-7354-4f30-967c-1a61ebc8c642",
            "album/ed36dd14-b176-3465-b88a-0973e8216bb6",
        ],
        "{asked:#?}"
    );
    assert_eq!(asked.len(), 24, "{asked:#?}");
    assert_eq!(library.unmapped().await, 2);

    // An album the server has under an id it fails on, listed unmapped.
    library.put("album-lookup-fails", "New");
    let failing = "album/22222222-2222-4222-8222-222222222222";
    assert_eq!(library.scan("known").await, [failing]);
    assert_eq!(library.scan("known").await, Vec::<String>::new());
    // A mapped file gone makes the scan read the unmapped files again,
    // against the library alone.
    std::fs::remove_file(Path::new(&library.music).join("Alan Watts/Om/01.mp3")).unwrap();
    assert_eq!(library.scan("known").await, Vec::<String>::new());
    assert_eq!(library.unmapped().await, 3);
    assert_eq!(library.scan("matched").await, [failing]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_does_not_answer_loses_no_file() {
    let library = Library::start("missing-down").await;
    library.put("om", "Alan Watts/Om");
    library.put("there-she-goes", "The La’s/There She Goes");
    let artists = library.count("SELECT count(*) FROM artists").await;
    let up = unarr_core::metadata::Upstreams::mock(&library.mock.url());
    // Nothing listens on the discard port.
    library
        .state
        .set_metadata_upstreams(unarr_core::metadata::Upstreams::mock("http://127.0.0.1:9"));
    library.scan("matched").await;
    assert_eq!(library.count("SELECT count(*) FROM artists").await, artists);
    assert_eq!(library.unmapped().await, 6);

    library.state.set_metadata_upstreams(up);
    library.scan("matched").await;
    assert_eq!(library.count("SELECT count(*) FROM artists").await, artists + 2);
    assert_eq!(library.unmapped().await, 0);
}

/// `MonitorTypes.Existing` (3) and `NewItemMonitorTypes.None` (1), which the
/// recording does not have: `AlbumMonitoredService` monitors the albums with
/// files once the added artist is refreshed and scanned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_root_folder_that_monitors_existing_albums_monitors_those_with_files() {
    let library = Library::start("missing-existing").await;
    library
        .state
        .db()
        .call(|conn| {
            conn.execute(
                "UPDATE root_folders SET default_monitor_option = 3, default_new_item_monitor_option = 1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    library.put("om", "Alan Watts/Om");
    library.put("there-she-goes", "The La’s/There She Goes");
    library.scan("matched").await;
    let (artists, albums, commands) = library
        .state
        .db()
        .call(|conn| {
            let added = "FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id
                 WHERE m.foreign_artist_id IN ('26e149d7-98bb-4d47-aa14-2030b1824376',
                                               'ff3e88b3-7354-4f30-967c-1a61ebc8c642')";
            let artists = conn
                .prepare(&format!("SELECT a.monitored, a.monitor_new_items {added}"))?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<(bool, i64)>, _>>()?;
            let albums = conn
                .prepare(&format!(
                    "SELECT title, monitored, EXISTS (SELECT 1 FROM track_files f WHERE f.album_id = b.id)
                       FROM albums b WHERE artist_metadata_id IN (SELECT m.id {added})"
                ))?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<(String, bool, bool)>, _>>()?;
            let commands = conn
                .prepare("SELECT name FROM commands ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok((artists, albums, commands))
        })
        .await
        .unwrap();
    assert_eq!(artists, [(true, 1), (true, 1)]);
    assert_eq!(
        albums.iter().filter(|(_, _, files)| *files).count(),
        2,
        "{albums:#?}"
    );
    assert!(albums.len() > 2, "{albums:#?}");
    for (title, monitored, files) in &albums {
        assert_eq!(monitored, files, "{title}: {albums:#?}");
    }
    assert!(commands.iter().any(|c| c == "RefreshArtist"), "{commands:?}");
    assert!(!commands.iter().any(|c| c.ends_with("Search")), "{commands:?}");
}
