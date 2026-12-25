//! Prowlarr sending a release of its own search to a download client: the
//! file fetched the way of the indexer, the client's mapped category, the
//! indexer's seed limits, and what each failure leaves behind. And the
//! tests of those clients.

use std::sync::Arc;

use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use unarr_core::downloadclients::{Client, ClientContext, ClientKind, DownloadClientDefinition, PROWLARR};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::categories;
use unarr_core::prowlarr::definitions::Definitions;
use unarr_core::prowlarr::release::{Protocol, Release};
use unarr_core::prowlarr::service::{DownloadError, GrabError, NabIndexer, Service};
use unarr_core::{store, Db, Personality};
use unarr_mock::clients::{MOCK_PASSWORD, MOCK_USER};
use unarr_mock::{fixtures_dir, Mock, API_KEY};

const TORRENT: &[u8] = include_bytes!(
    "../../../tests/fixtures/indexers/torznab/torrent/d2e4f6a8b0c2d4e6f8a0b2c4d6e8f0a2.torrent"
);
const MAGNET: &str = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=A.Show.S01E01";

/// A definition whose releases link to a page that links to the file.
const DEFINITION: &str = r#"---
id: two-steps
name: Two Steps
description: "Hand-made for Unarr's tests: the file is a link on the release's page"
language: en-US
type: public
encoding: UTF-8
links:
  - https://two-steps.test/
caps:
  categories:
    1: TV
  modes:
    search: [q]
settings: []
download:
  selectors:
    - selector: a.file
      attribute: href
search:
  paths:
    - path: /
  rows:
    selector: tr
  fields:
    title:
      selector: td
"#;

async fn site(request: Request) -> Response {
    let html = |page: &'static str| ([(header::CONTENT_TYPE, "text/html")], page).into_response();
    match request.uri().path() {
        "/release/1" => html("<html><body><a class=\"file\" href=\"/file/1\">Download</a></body></html>"),
        "/release/2" => html("<html><body>Log in first</body></html>"),
        "/file/1" => ([(header::CONTENT_TYPE, "application/x-bittorrent")], TORRENT).into_response(),
        "/file/text" => "not a torrent".into_response(),
        "/file/limited" => (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "7200")]).into_response(),
        "/file/broken" => StatusCode::BAD_GATEWAY.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 12, 12, 0, 0).unwrap()
}

struct Setup {
    service: Arc<Service>,
    db: Db,
    mock: Mock,
    base: String,
}

impl Setup {
    async fn new(name: &str) -> Setup {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, Router::new().fallback(site)).await.unwrap() });
        let definitions = std::env::temp_dir().join(format!("unarr-grabs-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&definitions).unwrap();
        std::fs::write(definitions.join("two-steps.yml"), DEFINITION).unwrap();
        let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
        let http = unarr_core::http::Clients::new(Personality::Prowlarr);
        let service = Service::shared(db.clone(), http.client, http.no_redirect);
        service.set_rate_limit(std::time::Duration::ZERO);
        service.set_definitions(Arc::new(Definitions::from_dir(definitions)));
        let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
        Setup {
            service,
            db,
            mock,
            base,
        }
    }

    fn indexer(&self, implementation: &str) -> NabIndexer {
        NabIndexer::from_provider(&Provider {
            kind: ProviderKind::Indexer,
            id: 1,
            name: "Site".into(),
            implementation: implementation.into(),
            config_contract: format!("{implementation}Settings"),
            settings: json!({
                "definitionFile": "two-steps",
                "baseUrl": self.base,
                "torrentBaseSettings": {"seedRatio": 1.5, "seedTime": 90},
            }),
            tags: Vec::new(),
            attributes: json!({"enable": true, "priority": 25, "redirect": true}),
        })
        .unwrap()
    }

    fn client(&self, kind: ClientKind, categories: Value) -> DownloadClientDefinition {
        let base = format!("/{}/", kind.implementation().to_lowercase());
        let provider = Provider {
            kind: ProviderKind::DownloadClient,
            id: 1,
            name: "Client".into(),
            implementation: kind.implementation().into(),
            config_contract: format!("{}Settings", kind.implementation()),
            settings: json!({
                "host": "127.0.0.1", "port": self.mock.port(), "urlBase": base,
                "username": MOCK_USER, "password": MOCK_PASSWORD, "apiKey": API_KEY,
                "category": "prowlarr",
            }),
            tags: Vec::new(),
            attributes: json!({"enable": true, "priority": 1, "categories": categories}),
        };
        DownloadClientDefinition::from_provider(PROWLARR, &provider).unwrap()
    }

    /// A release of the site, in `TV/HD`.
    fn release(&self, path: &str) -> Release {
        let mut release = Release::new(Protocol::Torrent);
        release.title = Some("A.Show.S01E01.1080p".into());
        release.guid = Some("1".into());
        release.indexer_id = 1;
        release.download_url = Some(format!("{}{path}", self.base));
        release.categories = vec![categories::by_id(5040).unwrap()];
        release
    }

    async fn grab(
        &self,
        indexer: &str,
        release: &Release,
        client: &DownloadClientDefinition,
    ) -> Result<Option<String>, GrabError> {
        let http = unarr_core::http::build(std::time::Duration::from_secs(10));
        let context = ClientContext::new(http, now());
        self.service
            .grab(
                release,
                &self.indexer(indexer),
                client,
                &context,
                "Prowlarr",
                "host",
                now(),
            )
            .await
    }

    /// The indexer's back-off level with its end, and whether each grab in
    /// the history went well.
    async fn left(&self) -> (i64, Option<DateTime<Utc>>, Vec<bool>) {
        self.db
            .call(|c| {
                let status = store::provider_status::provider_status(c, ProviderKind::Indexer, 1)?;
                let grabs = store::prowlarr::history_of_indexer(c, 1, None, None)?;
                let grabs = grabs.iter().map(|g| g.successful).collect();
                Ok((status.escalation_level, status.disabled_till, grabs))
            })
            .await
            .unwrap()
    }

    /// The body of the first request the client got at that address.
    fn sent(&self, path: &str) -> String {
        let requests = self.mock.requests();
        let sent = requests.iter().find(|r| r.path.ends_with(path));
        String::from_utf8_lossy(&sent.expect(path).body).into_owned()
    }
}

#[tokio::test]
async fn a_release_goes_to_the_client_as_its_indexer_and_the_client_say() {
    let s = Setup::new("sent").await;
    let mapped = json!([
        {"clientCategory": "films", "categories": [2000]},
        {"clientCategory": "series", "categories": [5000]},
    ]);
    let client = s.client(ClientKind::QBittorrent, mapped);
    // The link is to a page: only the definition finds the file.
    let id = s
        .grab("Cardigann", &s.release("/release/1"), &client)
        .await
        .unwrap();
    assert!(id.is_some_and(|id| id.len() == 40));
    let form = s.sent("torrents/add");
    for (field, value) in [
        ("category", "series"),
        ("ratioLimit", "1.5"),
        ("seedingTimeLimit", "90"),
    ] {
        let part = form
            .split("name=\"")
            .find(|p| p.starts_with(&format!("{field}\"")));
        let part = part.unwrap_or_else(|| panic!("no {field} in {form}"));
        assert!(part.contains(&format!("\r\n\r\n{value}\r\n")), "{field}: {part}");
    }
    assert_eq!(s.left().await, (0, None, vec![true]));
}

/// `GetCategoryForRelease`: a mapping of the release's own category goes
/// before one of its parent, whatever their order.
#[tokio::test]
async fn the_category_is_the_mapped_one_or_the_clients_own() {
    for (name, mapped, want) in [
        ("none", json!([]), "prowlarr"),
        (
            "other",
            json!([{"clientCategory": "films", "categories": [2000]}]),
            "prowlarr",
        ),
        (
            "both",
            json!([
                {"clientCategory": "series", "categories": [5000]},
                {"clientCategory": "hd", "categories": [5040]},
            ]),
            "hd",
        ),
    ] {
        let s = Setup::new(name).await;
        let client = s.client(ClientKind::Transmission, mapped);
        s.grab("Torznab", &s.release("/file/1"), &client).await.unwrap();
        let requests = s.mock.requests();
        let added = requests.iter().map(|r| String::from_utf8_lossy(&r.body));
        let added = added.filter(|b| b.contains("torrent-add")).collect::<Vec<_>>();
        assert_eq!(added.len(), 1, "{name}");
        assert!(
            added[0].contains(&format!("/{want}\"")),
            "{name}: {}",
            &added[0][..200]
        );
        assert!(!added[0].contains("labels"), "{name}");
    }
}

/// `DownloadService.SendReportToClient`: a release that is gone does not
/// count against the indexer, a site that asks to wait is left alone that
/// long, and what is no download error leaves no history.
#[tokio::test]
async fn a_failed_grab_leaves_what_the_original_leaves() {
    let failed = || DownloadError::Failed("Download failed".into());
    let cases = [
        (
            "Torznab",
            "/file/gone",
            DownloadError::Unavailable("Download failed".into()),
            0,
            vec![false],
        ),
        (
            "Torznab",
            "/file/limited",
            DownloadError::TooManyRequests("Download failed".into(), Some(chrono::Duration::hours(2))),
            // The first step that covers the two hours: three.
            6,
            vec![false],
        ),
        ("Torznab", "/file/broken", failed(), 1, vec![false]),
        (
            "Torznab",
            "/file/text",
            DownloadError::Invalid(
                "Invalid torrent file contents. Reason: Invalid torrent file specified".into(),
            ),
            1,
            vec![],
        ),
        (
            "Cardigann",
            "/release/2",
            DownloadError::Unprepared(String::new()),
            0,
            vec![],
        ),
    ];
    for (n, (indexer, path, want, level, grabs)) in cases.into_iter().enumerate() {
        let s = Setup::new(&format!("failed-{n}")).await;
        let client = s.client(ClientKind::QBittorrent, json!([]));
        let failure = s.grab(indexer, &s.release(path), &client).await.unwrap_err();
        let want = match want {
            DownloadError::Unprepared(_) => {
                DownloadError::Unprepared(format!("Download selectors didn't match for {}{path}", s.base))
            }
            other => other,
        };
        assert_eq!(failure, GrabError::Download(want), "{path}");
        let (left, until, history) = s.left().await;
        assert_eq!((left, history), (level, grabs), "{path}");
        if path == "/file/limited" {
            assert_eq!(until, Some(now() + chrono::Duration::hours(3)));
        }
    }
}

/// A magnet the client cannot take is tried as the file; one that is no
/// magnet is a release that could not be fetched.
#[tokio::test]
async fn a_magnet_is_checked_before_the_client_gets_it() {
    let s = Setup::new("magnet").await;
    let client = s.client(ClientKind::QBittorrent, json!([]));
    let mut release = s.release("/file/1");
    release.torrent.as_mut().unwrap().magnet_url = Some(MAGNET.into());
    s.grab("Torznab", &release, &client).await.unwrap();
    assert!(s
        .sent("torrents/add")
        .contains("c12fe1c06bba254a9dc9f519b335aa7c1367a88a"));

    s.mock.clear();
    s.mock.clients().qbittorrent_without_dht = true;
    s.grab("Torznab", &release, &client).await.unwrap();
    assert!(s.sent("torrents/add").contains("A.Show.S01E01.1080p.torrent"));
    release.download_url = Some(MAGNET.into());
    let failure = s.grab("Torznab", &release, &client).await.unwrap_err();
    let want = "Magnet not supported by download client. (Magnet Links without trackers not supported if DHT is disabled)";
    assert_eq!(failure, GrabError::Download(DownloadError::Failed(want.into())));

    release.torrent.as_mut().unwrap().magnet_url = Some("magnet:?dn=no-hash".into());
    let failure = s.grab("Torznab", &release, &client).await.unwrap_err();
    assert!(
        matches!(failure, GrabError::Download(DownloadError::Failed(_))),
        "{failure:?}"
    );
    assert_eq!(s.left().await.0, 1);
}

/// Property, message and detail of each failure of a client's test.
async fn tested(client: &DownloadClientDefinition) -> Vec<(String, String, String)> {
    let context = ClientContext::new(unarr_core::http::build(std::time::Duration::from_secs(10)), now());
    let failures = Client::new(client, &context).test().await;
    failures
        .into_iter()
        .map(|f| {
            (
                f.property_name,
                f.error_message,
                f.detailed_description.unwrap_or_default(),
            )
        })
        .collect()
}

/// `Test` of the four clients, with the category `prowlarr` that the
/// stand-ins of SABnzbd and NZBGet do not have, and a mapped one.
#[tokio::test]
async fn a_client_is_tested_as_prowlarr_does() {
    let s = Setup::new("tested").await;
    let mapped = json!([{"clientCategory": "series", "categories": [5000]}]);
    for (kind, name) in [(ClientKind::Sabnzbd, "Sabnzbd"), (ClientKind::Nzbget, "NZBGet")] {
        for (categories, property, which) in [
            (json!([]), "Category", "The category"),
            (mapped.clone(), "", "A mapped category"),
        ] {
            let detail = format!("{which} you entered doesn't exist in {name}. Go to {name} to create it.");
            assert_eq!(
                tested(&s.client(kind, categories)).await,
                [(property.into(), "Category does not exist".into(), detail)],
                "{name}"
            );
        }
    }
    // qBittorrent gets the ones it does not have; one that removes a torrent
    // at its limit is no concern of Prowlarr's.
    s.mock.clients().qbittorrent_removes_at_the_limit = true;
    assert_eq!(tested(&s.client(ClientKind::QBittorrent, mapped)).await, []);
    let known: Vec<String> = s.mock.clients().qbittorrent_categories.keys().cloned().collect();
    assert!(
        known.contains(&"series".into()) && known.contains(&"prowlarr".into()),
        "{known:?}"
    );

    let blank = json!([{"clientCategory": "", "categories": [5000]}]);
    let failed = tested(&s.client(ClientKind::Transmission, blank)).await;
    assert_eq!(
        failed,
        [("".into(), "Category can not be empty".into(), "".into())]
    );
}
