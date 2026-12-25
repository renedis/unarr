//! Issue #143: Sonarr's searches and RSS sync on the fixture's library (38
//! series, 16,000 scene mappings, 14 indexers enabled for interactive
//! search, 3,000 blocklisted releases of the series searched), against
//! mock indexers that answer at once with some 450 releases over the id
//! and title tiers and their pages.
//!
//! - The requests and the decisions are those recorded before the fix
//!   (`tests/fixtures/sonarr/search-speed/`): the same queries, tiers and
//!   pages, the same releases, rejections and order.
//! - The work the database does per release is bounded, counted in SQLite
//!   virtual machine steps, the same on every machine: a lookup that reads a
//!   whole table again for every release, as the scene mappings were read
//!   before, goes far over it.
//!
//! `UNARR_RECORD=1` writes the recordings again.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, TimeZone, Utc};
use unarr_core::decision::{self, Decision};
use unarr_core::search::{SearchService, Trigger};

use axum::extract::{Path as UrlPath, RawQuery, State};
use serde_json::json;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::{Db, Personality};

const API_KEY: &str = "0123456789abcdef0123456789abcdef";
/// "Doc (US)" in the fixture.
const SERIES_ID: i64 = 9;
const TVDB_ID: i64 = 433263;
/// Blocklist rows of the series searched, none of them its releases.
const BLOCKLISTED: usize = 3000;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sonarr")
}

/// One request an indexer received.
#[derive(Debug, Clone)]
struct Hit {
    indexer: i64,
    query: String,
}

#[derive(Clone, Default)]
struct Recorder {
    hits: Arc<Mutex<Vec<Hit>>>,
}

const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server title="mock" />
  <limits default="100" max="100" />
  <searching>
    <search available="yes" supportedParams="q" />
    <tv-search available="yes" supportedParams="q,season,ep,tvdbid,imdbid,tvmazeid,tmdbid" />
    <movie-search available="no" supportedParams="q" />
  </searching>
  <categories>
    <category id="5000" name="TV">
      <subcat id="5030" name="TV/SD" />
      <subcat id="5040" name="TV/HD" />
    </category>
  </categories>
</caps>"#;

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// The releases an indexer has for a query: the id query finds nothing on
/// the usenet indexers (1-3), so they go on to the title tier with both
/// titles; the torrent indexers find releases by id, two of them 130, over
/// two pages.
fn releases_for(indexer: i64, query: &str) -> Vec<(String, i64)> {
    let by_id = param(query, "tvdbid").is_some();
    let title = param(query, "q").unwrap_or("");
    let count = match (by_id, indexer) {
        (true, 1..=3) => 0,
        (true, 7 | 8) => 130,
        (true, _) => 15,
        (false, _) => 10,
    };
    let resolutions = ["720p", "1080p", "2160p", "480p"];
    let sources = [
        "WEB-DL.DDP5.1.H.264",
        "WEBRip.x264",
        "BluRay.x265",
        "HDTV.x264",
        "AMZN.WEB-DL.DDP5.1.H.265",
    ];
    (0..count)
        .map(|n| {
            let res = resolutions[n % resolutions.len()];
            let source = sources[(n / 4) % sources.len()];
            let group = format!("GRP{}", n % 7);
            let name = match n % 10 {
                // Season packs.
                0 | 5 => format!("Doc.US.S02.{res}.{source}-{group}"),
                // Another season, another series, an alias.
                1 => format!("Doc.US.S01E{:02}.{res}.{source}-{group}", 1 + n % 10),
                2 => format!("Doctor.Odyssey.S02E{:02}.{res}.{source}-{group}", 1 + n % 18),
                3 => format!("Doc.2025.S02E{:02}.{res}.{source}-{group}", 1 + n % 22),
                // Italian, which the fixture's profile asks for.
                6 => format!("Doc.US.S02E{:02}.ITA.ENG.{res}.{source}-{group}", 1 + n % 22),
                7 => format!("Doc.US.S02.ITA.{res}.{source}-{group}"),
                // Episodes of the season.
                _ => format!("Doc.US.S02E{:02}.{res}.{source}-{group}", 1 + n % 22),
            };
            let size = if matches!(n % 10, 0 | 5 | 7) {
                40_000_000_000
            } else {
                2_500_000_000
            } + n as i64 * 1_000_000;
            (format!("{name}.{}", title.len() % 3), size)
        })
        .collect()
}

fn feed(indexer: i64, query: &str) -> String {
    let all = releases_for(indexer, query);
    let offset: usize = param(query, "offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    let limit: usize = param(query, "limit").and_then(|o| o.parse().ok()).unwrap_or(100);
    let torrent = indexer > 3;
    let mut items = String::new();
    for (n, (title, size)) in all.iter().enumerate().skip(offset).take(limit) {
        let guid = format!("{indexer}-{}-{n}", query.len());
        let (mime, extra) = if torrent {
            (
                "application/x-bittorrent",
                format!(
                    r#"<torznab:attr name="seeders" value="{}" /><torznab:attr name="peers" value="{}" />"#,
                    5 + n,
                    10 + n
                ),
            )
        } else {
            ("application/x-nzb", String::new())
        };
        let ns = if torrent { "torznab" } else { "newznab" };
        items.push_str(&format!(
            r#"<item><title>{title}</title><guid>{guid}</guid><pubDate>Mon, 07 Dec 2026 1{h}:00:00 +0000</pubDate><size>{size}</size><enclosure url="http://127.0.0.1:9/get/{guid}" length="{size}" type="{mime}" /><{ns}:attr name="category" value="5040" /><{ns}:attr name="tvdbid" value="{TVDB_ID}" />{extra}</item>"#,
            h = n % 10,
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel>{items}</channel></rss>"#
    )
}

async fn answer(
    State(recorder): State<Recorder>,
    UrlPath(indexer): UrlPath<i64>,
    RawQuery(query): RawQuery,
) -> ([(&'static str, &'static str); 1], String) {
    let query = query.unwrap_or_default();
    let body = if param(&query, "t") == Some("caps") {
        CAPS.to_string()
    } else {
        recorder.hits.lock().unwrap().push(Hit {
            indexer,
            query: query.clone(),
        });
        feed(indexer, &query)
    };
    ([("content-type", "application/rss+xml")], body)
}

async fn mock_indexers(recorder: Recorder) -> SocketAddr {
    let app = axum::Router::new()
        .route("/{indexer}/api", axum::routing::get(answer))
        .with_state(recorder);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

/// The fixture's library in a database file, as Unarr keeps it, its
/// indexers pointed at the mock.
async fn library(root: &Path, address: SocketAddr) -> Db {
    let _ = std::fs::remove_dir_all(root);
    std::fs::create_dir_all(root).unwrap();
    let db = Db::open(&root.join("unarr-sonarr.db"), Personality::Sonarr).unwrap();
    unarr_import::sonarr::import(&fixture_dir().join("sonarr.db"), &db).expect("import fixture");
    db.call(move |conn| {
        for p in unarr_core::store::providers::list_providers(conn, ProviderKind::Indexer)? {
            let mut settings = p.settings.clone();
            settings["baseUrl"] = json!(format!("http://{address}/{}", p.id));
            settings["apiPath"] = json!("/api");
            settings["apiKey"] = json!(API_KEY);
            let moved = Provider {
                settings,
                ..p.clone()
            };
            unarr_core::store::providers::delete_provider(conn, ProviderKind::Indexer, p.id)?;
            unarr_core::store::providers::insert_provider(conn, &moved)?;
        }
        // The decisions are the same whatever room this machine's disk has.
        unarr_core::store::config::set_config(conn, "skipFreeSpaceCheckWhenImporting", "True")?;
        // A long blocklist for the series searched, none of it these
        // releases: every release the blocklist is checked for reads it.
        for n in 0..BLOCKLISTED {
            conn.execute(
                "INSERT INTO blocklist (series_id, episode_ids, source_title, date, protocol, indexer)
                 VALUES (?1, '[]', ?2, '2026-01-01T00:00:00Z', 'torrent', 'Torznab 7')",
                rusqlite::params![SERIES_ID, format!("Doc.US.S01E01.Grabbed.Before-OLD{n}")],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    db
}

/// SQLite virtual machine steps, counted on the database's connection
/// while it is installed.
static STEPS: AtomicU64 = AtomicU64::new(0);
/// The handler is called every this many steps.
const STEP_GRAIN: u64 = 100;

async fn count_steps(db: &Db, on: bool) {
    db.call(move |conn| {
        if on {
            conn.progress_handler(
                STEP_GRAIN as std::os::raw::c_int,
                Some(|| {
                    STEPS.fetch_add(STEP_GRAIN, Ordering::Relaxed);
                    false
                }),
            )?;
        } else {
            conn.progress_handler(0, None::<fn() -> bool>)?;
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// One line per decision: what the release is, what it was mapped to and
/// what was decided, in the order the decisions came.
fn describe(decisions: &[Decision]) -> String {
    let mut out = String::new();
    for d in decisions {
        let r = &d.remote;
        let parsed = r.parsed_or_default();
        let mut formats: Vec<&str> = r.custom_formats.iter().map(|f| f.name.as_str()).collect();
        formats.sort();
        let rejections: Vec<String> = d.rejections.iter().map(|x| x.to_string()).collect();
        out.push_str(&format!(
            "{} {} {} | series {:?} episodes {:?} season {} | quality {} v{} r{} | languages {:?} | formats {:?} score {} | {}\n",
            r.release.indexer_id,
            r.release.guid,
            r.release.title,
            r.series.as_ref().map(|s| s.id),
            r.episodes.iter().map(|e| e.id).collect::<Vec<_>>(),
            r.mapped_season_number,
            parsed.quality.quality.quality_id,
            parsed.quality.quality.version,
            parsed.quality.quality.real,
            r.languages,
            formats,
            r.custom_format_score,
            if rejections.is_empty() {
                "accepted".to_string()
            } else {
                rejections.join("; ")
            },
        ));
    }
    out
}

/// The requests, each with its indexer, sorted: they go out at once, in no
/// fixed order.
fn describe_requests(hits: &[Hit]) -> String {
    let mut lines: Vec<String> = hits
        .iter()
        .map(|h| format!("{} {}\n", h.indexer, h.query))
        .collect();
    lines.sort();
    lines.concat()
}

fn recorded(name: &str, got: &str) {
    let path = fixture_dir().join("search-speed").join(name);
    if std::env::var_os("UNARR_RECORD").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    if want != got {
        let first = want
            .lines()
            .zip(got.lines())
            .position(|(w, g)| w != g)
            .unwrap_or(want.lines().count().min(got.lines().count()));
        panic!(
            "{name} differs from the recording at line {}:\n want {:?}\n  got {:?}\n({} lines wanted, {} got)",
            first + 1,
            want.lines().nth(first),
            got.lines().nth(first),
            want.lines().count(),
            got.lines().count()
        );
    }
}

/// Steps per decided release the database may take. A batch reads each
/// question once and the lookups are indexed: some 150 a release in a
/// search, 800 in the RSS sync, whose releases are of many series. Before
/// the fix a release cost 49,000, most of them reading the 16,000 scene
/// mappings again and again; reading the series' blocklist again for each
/// release costs some 60,000 with its 3,000 rows.
const STEPS_PER_RELEASE: u64 = 3_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn searches_ask_the_same_and_decide_the_same_with_bounded_lookups() {
    let recorder = Recorder::default();
    let address = mock_indexers(recorder.clone()).await;
    let root = std::env::temp_dir().join(format!("unarr-sonarr-search-speed-{}", std::process::id()));
    let db = library(&root, address).await;
    let now: DateTime<Utc> = Utc.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap();
    let trigger = Trigger {
        user_invoked: true,
        interactive: true,
    };
    let episode_id = db
        .call(|conn| {
            Ok(unarr_core::store::episodes::find_episode(conn, SERIES_ID, 2, 5)?
                .expect("Doc (US) S02E05")
                .id)
        })
        .await
        .unwrap();
    let search = SearchService::new(db.clone());
    let prioritize = |decisions: Vec<Decision>| {
        let db = db.clone();
        async move {
            db.call(move |conn| {
                let catalog = decision::Catalog::load(conn, now)?;
                Ok(decision::prioritize(&catalog, now, decisions))
            })
            .await
            .unwrap()
        }
    };

    for name in ["season", "episode", "rss"] {
        recorder.hits.lock().unwrap().clear();
        count_steps(&db, true).await;
        STEPS.store(0, Ordering::Relaxed);
        let started = Instant::now();
        let decisions = match name {
            "season" => search
                .season_search(SERIES_ID, 2, false, false, trigger, now)
                .await
                .unwrap(),
            "episode" => search.episode_search(episode_id, trigger, now).await.unwrap(),
            _ => {
                let releases = unarr_core::indexers::IndexerService::new(db.clone())
                    .fetch_recent(now)
                    .await
                    .unwrap();
                decision::decide_off_thread(&db, Vec::new(), now, releases, decision::BatchInput::Rss)
                    .await
                    .unwrap()
            }
        };
        let steps = STEPS.load(Ordering::Relaxed);
        count_steps(&db, false).await;
        let decisions = prioritize(decisions).await;
        eprintln!(
            "{name}: {} decisions in {:?}, {steps} database steps",
            decisions.len(),
            started.elapsed()
        );
        assert!(!decisions.is_empty(), "{name}: the mock lists releases");
        let budget = STEPS_PER_RELEASE * decisions.len() as u64;
        let recording = std::env::var_os("UNARR_RECORD").is_some();
        assert!(
            recording || steps <= budget,
            "{name}: the database took {steps} steps for {} releases, over {budget}: a lookup per release reads a whole table?",
            decisions.len()
        );
        recorded(&format!("{name}-decisions.txt"), &describe(&decisions));
        let hits = recorder.hits.lock().unwrap().clone();
        recorded(&format!("{name}-requests.txt"), &describe_requests(&hits));
    }
    let _ = std::fs::remove_dir_all(&root);
}
