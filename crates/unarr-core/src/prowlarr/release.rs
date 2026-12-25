//! A release as Prowlarr carries it (`ReleaseInfo`, `TorrentInfo`): read
//! from a Newznab or Torznab feed (`RssParser`, `NewznabRssParser`,
//! `TorrentRssParser`, `TorznabRssParser`), written back as the served feed
//! (`NewznabResults.ToXml`) and as the search resource (`ReleaseResource`).

use chrono::{DateTime, Utc};
use roxmltree::{Document, Node};
use serde_json::{json, Value};

use super::caps::Capabilities;
use super::categories::IndexerCategory;
use super::xml::Element;
use crate::indexers::rss::{clean_xml, parse_date, parse_url, read_xml};

const NEWZNAB_NS: &str = "http://www.newznab.com/DTD/2010/feeds/attributes/";
const TORZNAB_NS: &str = "http://torznab.com/schemas/2015/feed";
const ATOM_NS: &str = "http://www.w3.org/2005/Atom";
const NZB_MIME: &str = "application/x-nzb";
const TORRENT_MIME: &str = "application/x-bittorrent";
const MAGNET_MIME: &str = "application/x-bittorrent;x-scheme-handler/magnet";

/// The two protocols (`DownloadProtocol`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Usenet,
    Torrent,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Usenet => "usenet",
            Protocol::Torrent => "torrent",
        }
    }
}

/// `DateTime.MinValue`, the date of a release that gave none.
fn min_value() -> DateTime<Utc> {
    chrono::TimeZone::with_ymd_and_hms(&Utc, 1, 1, 1, 0, 0, 0)
        .single()
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// `IndexerFlag`: name and description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flag(pub &'static str, pub &'static str);

pub const INTERNAL: Flag = Flag("internal", "Uploader is an internal release group");
pub const EXCLUSIVE: Flag = Flag(
    "exclusive",
    "An exclusive release that must not be uploaded anywhere else",
);
pub const FREELEECH: Flag = Flag("freeleech", "Download doesn't count toward ratio");
pub const NEUTRALLEECH: Flag = Flag("neutralleech", "Download and upload doesn't count toward ratio");
pub const HALFLEECH: Flag = Flag("halfleech", "Release counts 50% to ratio");
pub const SCENE: Flag = Flag("scene", "Uploader follows scene rules");
pub const DOUBLEUPLOAD: Flag = Flag("doubleupload", "Release counts as double upload");

/// What only a torrent has (`TorrentInfo`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Torrent {
    pub magnet_url: Option<String>,
    pub info_hash: Option<String>,
    pub seeders: Option<i32>,
    pub peers: Option<i32>,
    pub minimum_ratio: Option<f64>,
    pub minimum_seed_time: Option<i64>,
    pub download_volume_factor: Option<f64>,
    pub upload_volume_factor: Option<f64>,
    pub scene: Option<bool>,
}

/// `ReleaseInfo`, with `TorrentInfo`'s fields for a torrent.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub guid: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub size: Option<i64>,
    pub download_url: Option<String>,
    pub info_url: Option<String>,
    pub comment_url: Option<String>,
    pub indexer_id: i64,
    pub indexer: String,
    pub indexer_priority: i64,
    /// `private`, `public` or `semiPrivate`.
    pub indexer_privacy: String,
    pub protocol: Protocol,
    pub grabs: Option<i32>,
    pub files: Option<i32>,
    pub tvdb_id: i64,
    pub tvrage_id: i64,
    pub imdb_id: i64,
    pub tmdb_id: i64,
    pub trakt_id: i64,
    pub tvmaze_id: i64,
    pub douban_id: i64,
    pub year: i64,
    pub author: Option<String>,
    pub book_title: Option<String>,
    pub publisher: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub label: Option<String>,
    pub track: Option<String>,
    /// `None` for `DateTime.MinValue`.
    pub publish_date: Option<DateTime<Utc>>,
    pub poster_url: Option<String>,
    pub genres: Vec<String>,
    pub languages: Vec<String>,
    pub subs: Vec<String>,
    pub categories: Vec<IndexerCategory>,
    pub flags: Vec<Flag>,
    /// `Some` for a torrent, as `TorrentInfo`.
    pub torrent: Option<Torrent>,
}

impl Release {
    pub fn new(protocol: Protocol) -> Release {
        Release {
            guid: None,
            title: None,
            description: None,
            size: None,
            download_url: None,
            info_url: None,
            comment_url: None,
            indexer_id: 0,
            indexer: String::new(),
            indexer_priority: 0,
            indexer_privacy: "private".into(),
            protocol,
            grabs: None,
            files: None,
            tvdb_id: 0,
            tvrage_id: 0,
            imdb_id: 0,
            tmdb_id: 0,
            trakt_id: 0,
            tvmaze_id: 0,
            douban_id: 0,
            year: 0,
            author: None,
            book_title: None,
            publisher: None,
            artist: None,
            album: None,
            label: None,
            track: None,
            publish_date: None,
            poster_url: None,
            genres: Vec::new(),
            languages: Vec::new(),
            subs: Vec::new(),
            categories: Vec::new(),
            flags: Vec::new(),
            torrent: (protocol == Protocol::Torrent).then(Torrent::default),
        }
    }

    pub fn add_flag(&mut self, flag: Flag) {
        if !self.flags.contains(&flag) {
            self.flags.push(flag);
        }
    }

    /// `IndexerBase.CleanupReleases`, per release: the guid from the links
    /// when the feed gave none, the indexer's name, id, privacy and
    /// priority, and the flags a torrent's factors imply.
    pub fn complete(&mut self, indexer_id: i64, indexer: &str, privacy: &str, priority: i64) {
        if self.guid.as_deref().is_none_or(|g| g.trim().is_empty()) {
            let magnet = self.torrent.as_ref().and_then(|t| t.magnet_url.clone());
            if let Some(url) = self.download_url.clone().filter(|u| !u.trim().is_empty()) {
                self.guid = Some(url);
            } else if let Some(m) = magnet.filter(|m| !m.trim().is_empty()) {
                self.guid = Some(m);
            } else if let Some(info) = self.info_url.clone().filter(|u| !u.trim().is_empty()) {
                self.guid = Some(info);
            }
        }
        self.indexer_id = indexer_id;
        self.indexer = indexer.to_string();
        self.indexer_privacy = privacy.to_string();
        self.indexer_priority = priority;
        if let Some(t) = self.torrent.clone() {
            match t.download_volume_factor {
                Some(0.0) => self.add_flag(FREELEECH),
                Some(0.5) => self.add_flag(HALFLEECH),
                _ => {}
            }
            match t.upload_volume_factor {
                Some(0.0) => self.add_flag(NEUTRALLEECH),
                Some(2.0) => self.add_flag(DOUBLEUPLOAD),
                _ => {}
            }
            if t.scene == Some(true) {
                self.add_flag(SCENE);
            }
        }
    }

    /// `ReleaseInfo.Age*`: whole days, and hours and minutes as fractions.
    fn age(&self, now: DateTime<Utc>) -> (i64, f64, f64) {
        let published = self.publish_date.unwrap_or_else(min_value);
        let span = now - published;
        let ms = span.num_milliseconds() as f64;
        (span.num_days(), ms / 3_600_000.0, ms / 60_000.0)
    }

    /// `ReleaseResource`, with the download and magnet links given (the
    /// proxied ones).
    pub fn to_resource(
        &self,
        now: DateTime<Utc>,
        download_url: Option<String>,
        magnet_url: Option<String>,
    ) -> Value {
        let (age, age_hours, age_minutes) = self.age(now);
        let t = self.torrent.clone().unwrap_or_default();
        let leechers = match (t.peers, t.seeders) {
            (Some(p), Some(s)) => Some(p - s),
            _ => None,
        };
        let title = self.title.clone().unwrap_or_default();
        let extension = match self.protocol {
            Protocol::Torrent => ".torrent",
            Protocol::Usenet => ".nzb",
        };
        let mut resource = json!({
            "guid": self.guid,
            "age": age,
            "ageHours": age_hours,
            "ageMinutes": age_minutes,
            "size": self.size.unwrap_or(0),
            "files": self.files,
            "grabs": self.grabs,
            "indexerId": self.indexer_id,
            "indexer": self.indexer,
            "title": self.title,
            "sortTitle": super::indexers::normalize_title(&title),
            "imdbId": self.imdb_id,
            "tmdbId": self.tmdb_id,
            "tvdbId": self.tvdb_id,
            "tvMazeId": self.tvmaze_id,
            "publishDate": crate::time::format_utc(self.publish_date.unwrap_or_else(min_value)),
            "commentUrl": self.comment_url,
            "downloadUrl": download_url,
            "infoUrl": self.info_url,
            "posterUrl": self.poster_url,
            "indexerFlags": self.flags.iter().map(|f| f.0).collect::<Vec<_>>(),
            "categories": self.categories,
            "magnetUrl": magnet_url,
            "infoHash": t.info_hash,
            "seeders": t.seeders,
            "leechers": leechers,
            "protocol": self.protocol.as_str(),
            "fileName": format!("{title}{extension}"),
        });
        // The serializer leaves the nulls out.
        if let Value::Object(map) = &mut resource {
            map.retain(|_, v| !v.is_null());
        }
        resource
    }
}

/// Why a feed could not be read.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedError {
    /// `IndexerAuthException`.
    Auth(String),
    /// `RequestLimitReachedException`.
    RequestLimit,
    /// `NewznabException`, `TorznabException`: an `<error>` of another kind.
    Indexer(String),
    /// `UnsupportedFeedException`.
    Unsupported(String),
    /// `XmlException`.
    Xml(String),
}

impl FeedError {
    pub fn message(&self) -> String {
        match self {
            FeedError::Auth(m) | FeedError::Indexer(m) | FeedError::Unsupported(m) | FeedError::Xml(m) => {
                m.clone()
            }
            FeedError::RequestLimit => "API limit reached".into(),
        }
    }
}

/// The `<error>` of a Newznab or Torznab answer (`NewznabRssParser.CheckError`,
/// `TorznabRssParser.PreProcess`).
pub fn check_error(xml: &str, protocol: Protocol, request_url: &str) -> Result<(), FeedError> {
    let cleaned = clean_xml(xml);
    let Ok(doc) = read_xml(&cleaned) else {
        return Ok(());
    };
    check_error_doc(&doc, protocol, request_url)
}

fn check_error_doc(doc: &Document, protocol: Protocol, request_url: &str) -> Result<(), FeedError> {
    let Some(error) = doc.descendants().find(|n| n.has_tag_name("error")) else {
        return Ok(());
    };
    let code: i64 = error
        .attribute("code")
        .and_then(|c| c.trim().parse().ok())
        .unwrap_or(0);
    let message = error.attribute("description").unwrap_or("").to_string();
    let no_key = !request_url.contains("apikey=");
    match protocol {
        Protocol::Usenet => {
            if (100..=199).contains(&code) {
                return Err(FeedError::Auth(message));
            }
            if no_key && (message == "Missing parameter" || message.contains("apikey")) {
                return Err(FeedError::Auth("Indexer requires an API key".into()));
            }
            if message == "Request limit reached" {
                return Err(FeedError::RequestLimit);
            }
            Err(FeedError::Indexer(message))
        }
        Protocol::Torrent => {
            if (100..=199).contains(&code) {
                return Err(FeedError::Auth("Invalid API key".into()));
            }
            if no_key && message == "Missing parameter" {
                return Err(FeedError::Auth("Indexer requires an API key".into()));
            }
            if message == "Request limit reached" {
                return Err(FeedError::RequestLimit);
            }
            Err(FeedError::Indexer(format!("Torznab error detected: {message}")))
        }
    }
}

struct Enclosure<'a> {
    url: Option<&'a str>,
    mime: Option<&'a str>,
    length: i64,
}

fn enclosures<'a>(item: Node<'a, 'a>) -> Vec<Enclosure<'a>> {
    item.children()
        .filter(|n| n.has_tag_name("enclosure"))
        .map(|e| Enclosure {
            url: e.attribute("url"),
            mime: e.attribute("type"),
            length: e
                .attribute("length")
                .and_then(|l| l.trim().parse().ok())
                .unwrap_or(0),
        })
        .collect()
}

/// `RssParser.GetEnclosure`: the first of the preferred types, none else.
fn preferred<'a>(all: &'a [Enclosure<'a>], types: &[&str]) -> Option<&'a Enclosure<'a>> {
    types.iter().find_map(|t| all.iter().find(|e| e.mime == Some(*t)))
}

fn child_text<'a>(item: Node<'a, 'a>, name: &str) -> Option<String> {
    item.children()
        .find(|n| n.is_element() && n.tag_name().name() == name && n.tag_name().namespace().is_none())
        .map(|n| n.text().unwrap_or("").to_string())
}

fn attrs<'a>(item: Node<'a, 'a>, ns: &str, key: &str) -> Vec<String> {
    item.children()
        .filter(|n| n.is_element() && n.tag_name().name() == "attr" && n.tag_name().namespace() == Some(ns))
        .filter(|n| n.attribute("name").is_some_and(|k| k.eq_ignore_ascii_case(key)))
        .filter_map(|n| n.attribute("value").map(str::to_string))
        .collect()
}

fn attr<'a>(item: Node<'a, 'a>, ns: &str, key: &str) -> Option<String> {
    attrs(item, ns, key).into_iter().next()
}

/// `GetIntAttribute`: the first of the names that holds an integer, else 0.
fn int_attr<'a>(item: Node<'a, 'a>, ns: &str, keys: &[&str]) -> i64 {
    keys.iter()
        .find_map(|k| attr(item, ns, k).and_then(|v| v.trim().parse::<i32>().ok()))
        .map_or(0, i64::from)
}

/// `string.TrimEnd("#comments")`: every trailing occurrence.
fn trim_end_comments(s: &str) -> &str {
    let mut out = s;
    while let Some(rest) = out.strip_suffix("#comments") {
        out = rest;
    }
    out
}

/// `Uri.IsWellFormedUriString(url, UriKind.Absolute)`, near enough.
fn is_absolute(url: &Option<String>) -> bool {
    url.as_deref()
        .is_some_and(|u| reqwest::Url::parse(u).is_ok() && !u.contains(' '))
}

/// Read a Newznab (`Usenet`) or Torznab (`Torrent`) answer into releases,
/// the categories mapped with the indexer's capabilities. Items the
/// original drops (no NZB enclosure, an IMDb id it cannot read) are left
/// out; a feed of the other protocol yields nothing.
pub fn parse_feed(
    xml: &str,
    protocol: Protocol,
    request_url: &str,
    caps: &Capabilities,
) -> Result<Vec<Release>, FeedError> {
    let cleaned = clean_xml(xml);
    let doc = read_xml(&cleaned).map_err(|e| FeedError::Xml(e.to_string()))?;
    check_error_doc(&doc, protocol, request_url)?;
    let Some(channel) = doc.root_element().children().find(|n| n.has_tag_name("channel")) else {
        return Ok(Vec::new());
    };
    let items: Vec<Node> = channel.children().filter(|n| n.has_tag_name("item")).collect();
    let (ns, types): (&str, &[&str]) = match protocol {
        Protocol::Usenet => (NEWZNAB_NS, &[NZB_MIME]),
        Protocol::Torrent => (TORZNAB_NS, &[TORRENT_MIME, MAGNET_MIME]),
    };
    let mut releases = Vec::new();
    for item in &items {
        match parse_item(*item, protocol, ns, types, request_url, caps) {
            Ok(Some(r)) => releases.push(r),
            Ok(None) => {}
            Err(FeedError::Unsupported(m)) => return Err(FeedError::Unsupported(m)),
            Err(e) => tracing::warn!(
                "An error occurred while processing feed item from {request_url}: {}",
                e.message()
            ),
        }
    }
    // PostProcess: enclosures of the other protocol only.
    let mut found: Vec<&str> = items
        .iter()
        .flat_map(|i| enclosures(*i).into_iter().filter_map(|e| e.mime))
        .collect();
    found.dedup();
    if !found.is_empty() && !found.iter().any(|t| types.contains(t)) {
        let other: &[&str] = match protocol {
            Protocol::Usenet => &[TORRENT_MIME, MAGNET_MIME],
            Protocol::Torrent => &[NZB_MIME],
        };
        if found.iter().any(|t| other.contains(t)) {
            return Ok(Vec::new());
        }
    }
    Ok(releases)
}

fn parse_item(
    item: Node,
    protocol: Protocol,
    ns: &str,
    types: &[&str],
    request_url: &str,
    caps: &Capabilities,
) -> Result<Option<Release>, FeedError> {
    let all = enclosures(item);
    if protocol == Protocol::Usenet && !all.iter().any(|e| e.mime.is_none() || e.mime == Some(NZB_MIME)) {
        return Ok(None);
    }
    let mut r = Release::new(protocol);
    r.guid = Some(child_text(item, "guid").unwrap_or_else(|| uuid_like(item)));
    r.title = Some(child_text(item, "title").unwrap_or_else(|| "Unknown".into()));
    r.description = child_text(item, "description");
    // The publish date: Newznab's `usenetdate`, else `pubDate`.
    let usenet_date = (protocol == Protocol::Usenet)
        .then(|| attr(item, ns, "usenetdate"))
        .flatten()
        .filter(|d| !d.trim().is_empty());
    let date_text = match usenet_date {
        Some(d) => d,
        None => {
            let d = child_text(item, "pubDate").unwrap_or_default();
            if d.trim().is_empty() {
                return Err(FeedError::Unsupported(
                    "Each item in the RSS feed must have a pubDate element with a valid publish date.".into(),
                ));
            }
            d
        }
    };
    r.publish_date =
        Some(parse_date(&date_text).ok_or_else(|| FeedError::Xml(format!("Unable to parse {date_text}")))?);
    // The download link: the preferred enclosure's, else the first fitting.
    let mut url = preferred(&all, types).and_then(|e| parse_url(e.url, request_url));
    if !is_absolute(&url) {
        url = match protocol {
            Protocol::Usenet => all
                .iter()
                .find(|e| e.mime.is_none() || e.mime == Some(NZB_MIME))
                .and_then(|e| e.url.map(str::to_string))
                .or(url),
            Protocol::Torrent => all.first().and_then(|e| parse_url(e.url, request_url)),
        };
    }
    r.download_url = url;
    let comments = child_text(item, "comments").unwrap_or_default();
    r.info_url = parse_url(Some(trim_end_comments(&comments)), request_url);
    r.comment_url = parse_url(Some(&comments), request_url);
    // Categories: the namespace's attributes, else plain `<category>`.
    let mut cats = attrs(item, ns, "category");
    if cats.is_empty() {
        cats = item
            .children()
            .filter(|n| {
                n.is_element() && n.tag_name().name() == "category" && n.tag_name().namespace().is_none()
            })
            .map(|n| n.text().unwrap_or("").to_string())
            .collect();
    }
    for c in cats {
        r.categories.extend(caps.categories.map_tracker_to_newznab(&c));
    }
    // Languages.
    let mut langs = attrs(item, ns, "language");
    if langs.is_empty() {
        langs = item
            .children()
            .filter(|n| {
                n.is_element() && n.tag_name().name() == "language" && n.tag_name().namespace().is_none()
            })
            .map(|n| n.text().unwrap_or("").to_string())
            .collect();
    }
    for l in langs {
        match protocol {
            Protocol::Usenet => r.languages.extend(
                l.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            ),
            Protocol::Torrent => {
                if !l.trim().is_empty() {
                    r.languages.push(l);
                }
            }
        }
    }
    // Size: the attribute, else the enclosure's length.
    r.size = Some(
        attr(item, ns, "size")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or_else(|| preferred(&all, types).map_or(0, |e| e.length)),
    );
    if protocol == Protocol::Torrent {
        let info_hash = attr(item, ns, "infohash").unwrap_or_default();
        let magnet = attr(item, ns, "magneturl").unwrap_or_default();
        let seeders_text = attr(item, ns, "seeders").filter(|s| !s.trim().is_empty());
        let seeders = match &seeders_text {
            Some(s) => Some(
                s.trim()
                    .parse::<i32>()
                    .map_err(|e| FeedError::Xml(e.to_string()))?,
            ),
            None => None,
        };
        let peers = match attr(item, ns, "peers").filter(|s| !s.trim().is_empty()) {
            Some(p) => Some(
                p.trim()
                    .parse::<i32>()
                    .map_err(|e| FeedError::Xml(e.to_string()))?,
            ),
            None => match (
                &seeders_text,
                attr(item, ns, "leechers").filter(|s| !s.trim().is_empty()),
            ) {
                (Some(s), Some(l)) => Some(
                    s.trim()
                        .parse::<i32>()
                        .map_err(|e| FeedError::Xml(e.to_string()))?
                        + l.trim()
                            .parse::<i32>()
                            .map_err(|e| FeedError::Xml(e.to_string()))?,
                ),
                _ => None,
            },
        };
        // `GetImdbId(item).Substring(2)`, read only to fail as the original does.
        if let Some(imdb) = attr(item, ns, "imdbid").filter(|s| !s.trim().is_empty()) {
            let rest = imdb.get(2..).unwrap_or("");
            if rest.get(2..).is_none_or(|d| d.trim().parse::<i32>().is_err()) {
                return Err(FeedError::Xml(format!("Unreadable IMDb id {imdb}")));
            }
        }
        let factor = |key: &str| -> f64 {
            attr(item, ns, key)
                .and_then(|v| v.trim().parse::<f32>().ok())
                .map_or(1.0, f64::from)
        };
        let (down, up) = (factor("downloadvolumefactor"), factor("uploadvolumefactor"));
        if up == 2.0 {
            r.add_flag(DOUBLEUPLOAD);
        }
        if down == 0.5 {
            r.add_flag(HALFLEECH);
        }
        if down == 0.0 {
            r.add_flag(FREELEECH);
        }
        let tags = attrs(item, ns, "tag");
        if tags.iter().any(|t| t.eq_ignore_ascii_case("internal")) {
            r.add_flag(INTERNAL);
        }
        if tags.iter().any(|t| t.eq_ignore_ascii_case("scene")) {
            r.add_flag(SCENE);
        }
        r.torrent = Some(Torrent {
            magnet_url: Some(magnet),
            info_hash: Some(info_hash),
            seeders,
            peers,
            download_volume_factor: Some(down),
            upload_volume_factor: Some(up),
            ..Torrent::default()
        });
    }
    r.imdb_id = int_attr(item, ns, &["imdb", "imdbid"]);
    r.tmdb_id = int_attr(item, ns, &["tmdbid", "tmdb"]);
    r.tvdb_id = int_attr(item, ns, &["tvdbid", "tvdb"]);
    r.tvmaze_id = int_attr(item, ns, &["tvmazeid", "tvmaze"]);
    r.trakt_id = int_attr(item, ns, &["traktid", "trakt"]);
    r.tvrage_id = int_attr(item, ns, &["rageid"]);
    r.grabs = Some(int_attr(item, ns, &["grabs"]) as i32);
    r.files = Some(int_attr(item, ns, &["files"]) as i32);
    r.poster_url = attr(item, ns, "coverurl").and_then(|u| parse_url(Some(&u), request_url));
    Ok(Some(r))
}

/// `Guid.NewGuid()` for an item without a guid: random, as there.
fn uuid_like(item: Node) -> String {
    let seed = format!("{:?}{:?}", item.id(), std::time::SystemTime::now());
    let d = ring::digest::digest(&ring::digest::SHA256, seed.as_bytes());
    let h: String = d.as_ref()[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `RemoveInvalidXMLChars`: control characters and lone surrogates out.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            let n = c as u32;
            !(n <= 0x08
                || n == 0x0B
                || n == 0x0C
                || (0x0E..=0x1F).contains(&n)
                || (0x7F..=0x9F).contains(&n)
                || c == '\u{FEFF}'
                || c == '\u{FFFE}'
                || c == '\u{FFFF}')
        })
        .collect()
}

/// `XmlDateFormat`: `ddd, dd MMM yyyy HH:mm:ss zzz` without the colon, in
/// UTC as the dates are read.
fn xml_date(d: DateTime<Utc>) -> String {
    d.format("%a, %d %b %Y %H:%M:%S +0000").to_string()
}

/// A double as .NET prints it (`ToString()`): shortest round trip.
fn number(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// `NewznabResults.ToXml`: the served feed. The releases' links are the
/// ones to serve (proxied); `now` stands for a release without a date.
pub fn to_xml(releases: &[Release], protocol: Protocol, prefer_magnet: bool, now: DateTime<Utc>) -> String {
    let (prefix, ns) = match protocol {
        Protocol::Torrent => ("torznab", TORZNAB_NS),
        Protocol::Usenet => ("newznab", NEWZNAB_NS),
    };
    let nab = |name: &str, value: Option<String>| {
        value.map(|v| {
            Element::new(&format!("{prefix}:attr"))
                .attr("name", name)
                .attr("value", v)
        })
    };
    let items = releases.iter().map(|r| {
        let t = r.torrent.clone().unwrap_or_default();
        let download = if prefer_magnet {
            t.magnet_url.clone().or_else(|| r.download_url.clone())
        } else {
            r.download_url.clone().or_else(|| t.magnet_url.clone())
        };
        let link = download.clone().unwrap_or_default();
        let mut e = Element::new("item")
            .child(Element::new("title").text_opt(r.title.as_deref().map(clean)))
            .child(Element::new("description").text_opt(r.description.as_deref().map(clean)))
            .child(Element::new("guid").text_opt(r.guid.clone()))
            .child(
                Element::new("prowlarrindexer")
                    .attr("id", r.indexer_id)
                    .attr(
                        "type",
                        match r.indexer_privacy.as_str() {
                            "private" => "private",
                            "public" => "public",
                            _ => "semi-private",
                        },
                    )
                    .text(&r.indexer),
            )
            .child_opt(r.info_url.as_ref().map(|u| Element::new("comments").text(u)))
            .child(Element::new("pubDate").text(xml_date(r.publish_date.unwrap_or(now))))
            .child(Element::new("size").text_opt(r.size))
            .child(Element::new("link").text(&link))
            .children(r.categories.iter().map(|c| Element::new("category").text(c.id)))
            .child(
                Element::new("enclosure")
                    .attr("url", &link)
                    .attr_opt("length", r.size)
                    .attr(
                        "type",
                        match protocol {
                            Protocol::Torrent => TORRENT_MIME,
                            Protocol::Usenet => NZB_MIME,
                        },
                    ),
            );
        let id = |v: i64| (v != 0).then(|| v.to_string());
        let mut attrs: Vec<Option<Element>> = Vec::new();
        attrs.extend(
            r.categories
                .iter()
                .map(|c| nab("category", Some(c.id.to_string()))),
        );
        attrs.extend(r.flags.iter().map(|f| nab("tag", Some(f.0.to_string()))));
        attrs.extend(r.languages.iter().map(|l| nab("language", Some(l.clone()))));
        attrs.extend(r.subs.iter().map(|s| nab("subs", Some(s.clone()))));
        attrs.push(nab("genre", Some(r.genres.join(", "))));
        attrs.push(nab("rageid", id(r.tvrage_id)));
        attrs.push(nab("tvdbid", id(r.tvdb_id)));
        attrs.push(nab("imdb", (r.imdb_id != 0).then(|| format!("{:07}", r.imdb_id))));
        attrs.push(nab("tmdbid", id(r.tmdb_id)));
        attrs.push(nab("traktid", id(r.trakt_id)));
        attrs.push(nab("tvmazeid", id(r.tvmaze_id)));
        attrs.push(nab("doubanid", id(r.douban_id)));
        attrs.push(nab("seeders", t.seeders.map(|s| s.to_string())));
        attrs.push(nab("files", r.files.map(|s| s.to_string())));
        attrs.push(nab("grabs", r.grabs.map(|s| s.to_string())));
        attrs.push(nab("peers", t.peers.map(|s| s.to_string())));
        attrs.push(nab("year", id(r.year)));
        attrs.push(nab("author", r.author.as_deref().map(clean)));
        attrs.push(nab("booktitle", r.book_title.as_deref().map(clean)));
        attrs.push(nab("artist", r.artist.as_deref().map(clean)));
        attrs.push(nab("album", r.album.as_deref().map(clean)));
        attrs.push(nab("label", r.label.as_deref().map(clean)));
        attrs.push(nab("track", r.track.as_deref().map(clean)));
        attrs.push(nab("infohash", t.info_hash.as_deref().map(clean)));
        attrs.push(nab("minimumratio", t.minimum_ratio.map(number)));
        attrs.push(nab("minimumseedtime", t.minimum_seed_time.map(|s| s.to_string())));
        attrs.push(nab("downloadvolumefactor", t.download_volume_factor.map(number)));
        attrs.push(nab("uploadvolumefactor", t.upload_volume_factor.map(number)));
        attrs.push(nab("coverurl", r.poster_url.clone()));
        e = e.children(attrs.into_iter().flatten());
        e
    });
    Element::new("rss")
        .attr("version", "1.0")
        .attr("xmlns:atom", ATOM_NS)
        .attr(&format!("xmlns:{prefix}"), ns)
        .child(
            Element::new("channel")
                .child(
                    Element::new("atom:link")
                        .attr("rel", "self")
                        .attr("type", "application/rss+xml"),
                )
                .child(Element::new("title").text("Prowlarr"))
                .children(items),
        )
        .document()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_in_a_release_is_escaped_in_the_served_xml() {
        let title = "The <Pitt> & Co ]]> \"S01\" 'E01'";
        let link = "https://indexer.example/get?id=1&apikey=k&name=<x>";
        let mut r = Release::new(Protocol::Usenet);
        r.title = Some(title.into());
        r.description = Some("a ]]> b <![CDATA[ c".into());
        r.download_url = Some(link.into());
        r.artist = Some("AC/DC & <friends>".into());
        let xml = to_xml(&[r], Protocol::Usenet, false, Utc::now());
        let doc = roxmltree::Document::parse(&xml).expect("well-formed XML");
        let item = doc
            .descendants()
            .find(|n| n.has_tag_name("item"))
            .expect("the item");
        let text = |name: &str| {
            item.children()
                .find(|n| n.has_tag_name(name))
                .and_then(|n| n.text())
                .map(str::to_string)
        };
        assert_eq!(text("title").as_deref(), Some(title));
        assert_eq!(text("description").as_deref(), Some("a ]]> b <![CDATA[ c"));
        assert_eq!(text("link").as_deref(), Some(link));
        let enclosure = item.children().find(|n| n.has_tag_name("enclosure")).unwrap();
        assert_eq!(enclosure.attribute("url"), Some(link));
        let artist = item
            .children()
            .find(|n| n.attribute("name") == Some("artist"))
            .and_then(|n| n.attribute("value"));
        assert_eq!(artist, Some("AC/DC & <friends>"));
    }

    #[test]
    fn a_comments_link_loses_its_anchor_for_the_info_url() {
        assert_eq!(
            trim_end_comments("http://x/details/1#comments"),
            "http://x/details/1"
        );
        assert_eq!(trim_end_comments("http://x/details/1"), "http://x/details/1");
    }

    #[test]
    fn doubles_print_as_dotnet_does() {
        assert_eq!(number(1.0), "1");
        assert_eq!(number(0.5), "0.5");
    }
}
