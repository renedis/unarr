//! Torrent RSS Feed (`Definitions/TorrentRss`): any RSS feed of torrents.
//! The feed's shape is detected once a week (`TorrentRssSettingsDetector`,
//! `TorrentRssParserFactory`) and read by `TorrentRssParser`, or by
//! `EzrssTorrentRssParser` for EZTV's; both rest on `RssParser`, ported
//! here as they read a generic feed.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use roxmltree::{Document, Node};
use serde_json::Value;

use super::gazelle::status_name;
use super::util::{self, ACCEPT_RSS};
use super::{map_all, params, std_cat, Chain, ParseError, Side, Site, Spec};
use crate::indexers::rss::{clean_xml, parse_date, parse_url, read_xml};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{cookie_header_to_pairs, Response};
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::Criteria;
use crate::sync::Recover;

static SPEC: Spec = Spec {
    privacy: "public",
    supports_search: false,
    ..Spec::torrent("TorrentRssIndexer", &[""])
};

const TORRENT_MIME: &str = "application/x-bittorrent";
const MAGNET_MIME: &str = "application/x-bittorrent;x-scheme-handler/magnet";
const EZRSS_NS: &str = "http://xmlns.ezrss.it/0.1/";
/// `TorrentRssSettingsDetector.ValidSizeThreshold`.
const VALID_SIZE: i64 = 2 * 1024 * 1024;
/// How long a feed's detected shape is kept.
const SHAPE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

static SEEDERS: util::Re =
    util::Re::new(|| util::regex(r"(?i)(Seeder)s?:\s+(?<value>\d+)|(?<value2>\d+)\s+(seeder)s?"));
static LEECHERS: util::Re =
    util::Re::new(|| util::regex(r"(?i)(Leecher)s?:\s+(?<value>\d+)|(?<value2>\d+)\s+(leecher)s?"));
static PEERS: util::Re =
    util::Re::new(|| util::regex(r"(?i)(Peer)s?:\s+(?<value>\d+)|(?<value2>\d+)\s+(peer)s?"));

/// `TorrentRssIndexerParserSettings`.
#[derive(Debug, Clone, Default, PartialEq)]
struct Shape {
    eztv: bool,
    seeders_in_description: bool,
    enclosure_url: bool,
    enclosure_length: bool,
    size_in_description: bool,
    size_element: Option<&'static str>,
}

/// `_settingsCache`: the shapes detected, by the indexer's settings.
static SHAPES: Mutex<Option<HashMap<String, (Shape, Instant)>>> = Mutex::new(None);

pub struct TorrentRss {
    base_url: String,
    cookie: String,
    allow_zero_size: bool,
    default_size: Option<f64>,
    key: String,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    if implementation != "TorrentRssIndexer" {
        return None;
    }
    Some(Box::new(TorrentRss {
        base_url: settings["baseUrl"].as_str().unwrap_or("").to_string(),
        cookie: settings["cookie"].as_str().unwrap_or("").to_string(),
        allow_zero_size: settings["allowZeroSize"].as_bool().unwrap_or(false),
        default_size: settings["defaultReleaseSize"].as_f64(),
        key: settings.to_string(),
    }))
}

// --- RssParser, TorrentRssParser and EzrssTorrentRssParser

/// The parser's switches.
#[derive(Debug, Clone, Default)]
struct Parser {
    eztv: bool,
    guid_info_url: bool,
    enclosure_url: bool,
    enclosure_length: bool,
    size_in_description: bool,
    seeders_in_description: bool,
    size_element: Option<&'static str>,
    default_size: Option<f64>,
    default_seeders: Option<i32>,
}

impl Parser {
    fn ezrss() -> Parser {
        Parser {
            eztv: true,
            guid_info_url: true,
            enclosure_url: true,
            ..Parser::default()
        }
    }
}

struct Enclosure {
    url: Option<String>,
    mime: Option<String>,
    length: i64,
}

fn child<'a>(item: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    item.children()
        .find(|n| n.is_element() && n.tag_name().name() == name && n.tag_name().namespace().is_none())
}

/// `XElement.Value`: the text of the element and its descendants.
fn value(n: Node) -> String {
    n.descendants()
        .filter(|d| d.is_text())
        .filter_map(|d| d.text())
        .collect()
}

fn child_value(item: Node, name: &str) -> Option<String> {
    child(item, name).map(value)
}

/// `FindDecendants(name)`: the descendants of that local name.
fn descendants<'a>(item: Node<'a, 'a>, name: &str) -> Vec<Node<'a, 'a>> {
    item.descendants()
        .skip(1)
        .filter(|n| n.is_element() && n.tag_name().name() == name)
        .collect()
}

/// `SingleOrDefault()` of the descendants, failing on more than one.
fn single<'a>(item: Node<'a, 'a>, name: &str) -> Result<Option<Node<'a, 'a>>, String> {
    let found = descendants(item, name);
    if found.len() > 1 {
        return Err("Sequence contains more than one element".into());
    }
    Ok(found.into_iter().next())
}

/// The `(int)` and `(long)` casts of an element.
fn cast(n: Node) -> Result<i64, String> {
    let v = value(n);
    v.trim()
        .parse::<i64>()
        .map_err(|_| format!("The input string '{v}' was not in a correct format."))
}

fn enclosures(item: Node) -> Vec<Enclosure> {
    item.children()
        .filter(|n| {
            n.is_element() && n.tag_name().name() == "enclosure" && n.tag_name().namespace().is_none()
        })
        .map(|e| Enclosure {
            url: e.attribute("url").map(str::to_string),
            mime: e.attribute("type").map(str::to_string),
            length: e
                .attribute("length")
                .and_then(|l| l.trim().parse().ok())
                .unwrap_or(0),
        })
        .collect()
}

/// `GetEnclosure`: the first of a preferred type, none otherwise.
fn enclosure(item: Node) -> Option<Enclosure> {
    let all = enclosures(item);
    for mime in [TORRENT_MIME, MAGNET_MIME] {
        if let Some(i) = all.iter().position(|e| e.mime.as_deref() == Some(mime)) {
            return all.into_iter().nth(i);
        }
    }
    None
}

/// `RssParser.ParseSize`, white space around a number of bytes included.
fn parse_size(text: &str) -> i64 {
    if text.trim().is_empty() {
        return 0;
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return text.parse().unwrap_or(0);
    }
    if text.trim().chars().all(|c| c.is_ascii_digit()) {
        return 0;
    }
    crate::indexers::rss::parse_size(text, true)
}

/// The value of the first alternative that matched.
fn number(re: &fancy_regex::Regex, text: &str) -> Option<i32> {
    let caps = re.captures(text).ok().flatten()?;
    caps.name("value")
        .or_else(|| caps.name("value2"))
        .and_then(|m| m.as_str().parse().ok())
}

/// `MagnetLink.Parse(url).InfoHashes.V1OrV2.ToHex()`.
fn magnet_hash(magnet: &str) -> Option<String> {
    let xt = crate::prowlarr::cardigann::parseutil::get_argument_from_query_string(magnet, "xt").ok()?;
    let hash = xt.strip_prefix("urn:btih:")?;
    if hash.len() == 40 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(hash.to_uppercase());
    }
    if hash.len() == 32 {
        let mut bits: u64 = 0;
        let mut count = 0;
        let mut out = String::new();
        for c in hash.chars() {
            let v = match c.to_ascii_uppercase() {
                c @ 'A'..='Z' => c as u64 - 'A' as u64,
                c @ '2'..='7' => c as u64 - '2' as u64 + 26,
                _ => return None,
            };
            bits = (bits << 5) | v;
            count += 5;
            if count >= 8 {
                count -= 8;
                out.push_str(&format!("{:02X}", (bits >> count) & 0xff));
            }
        }
        return Some(out);
    }
    None
}

impl Parser {
    /// `PreProcess`.
    fn pre_process(&self, r: &Response, doc: Option<&Document>) -> Result<(), ParseError> {
        let base = |r: &Response| -> Result<(), ParseError> {
            if r.status != 200 {
                return Err(ParseError::Indexer(format!(
                    "Indexer API call resulted in an unexpected StatusCode [{}]",
                    status_name(r.status)
                )));
            }
            let html = r.content_type().is_some_and(|c| c.contains("text/html"));
            let accepts = r
                .request
                .header("Accept")
                .is_some_and(|a| !a.contains("text/html"));
            if html && accepts {
                return Err(ParseError::Indexer(
                    "Indexer responded with html content. Site is likely blocked or unavailable.".into(),
                ));
            }
            Ok(())
        };
        if !self.eztv {
            return base(r);
        }
        if r.has_http_error() {
            base(r)?;
        }
        if let Some(doc) = doc {
            let items = items(doc);
            if items.len() == 1
                && child_value(items[0], "title").unwrap_or_else(|| "Unknown".into())
                    == "No items exist - Try again later"
            {
                return Err(ParseError::Indexer("No results were found".into()));
            }
        }
        Ok(())
    }

    /// `ParseResponse`.
    fn parse(&self, r: &Response) -> Result<Vec<Release>, ParseError> {
        if !self.eztv {
            self.pre_process(r, None)?;
        }
        let text = clean_xml(&r.content());
        let doc = load(&text)?;
        if self.eztv {
            self.pre_process(r, Some(&doc))?;
        }
        let url = r.request.url.clone();
        let mut out = Vec::new();
        for item in items(&doc) {
            match self.item(item, &url) {
                Ok(rel) => out.push(rel),
                Err(ItemError::Unsupported(m)) => return Err(ParseError::Other(m)),
                Err(ItemError::Other(m)) => {
                    tracing::error!("An error occurred while processing feed item from {url}: {m}");
                }
            }
        }
        Ok(out)
    }

    fn info_hash(&self, item: Node, download: Option<&str>) -> Result<Option<String>, String> {
        if self.eztv {
            return Ok(single(item, "infoHash")?.map(value));
        }
        Ok(self.magnet(item, download)?.and_then(|m| magnet_hash(&m)))
    }

    fn magnet(&self, item: Node, download: Option<&str>) -> Result<Option<String>, String> {
        if self.eztv {
            return Ok(single(item, "magnetURI")?.map(value));
        }
        Ok(download.filter(|d| d.starts_with("magnet:")).map(str::to_string))
    }

    fn seeders(&self, item: Node) -> Result<Option<i32>, String> {
        if self.eztv {
            if let Some(n) = single(item, "seeds")? {
                return Ok(Some(cast(n)? as i32));
            }
        }
        if self.seeders_in_description {
            if let Some(d) = child_value(item, "description") {
                if let Some(s) = number(&SEEDERS, &d) {
                    return Ok(Some(s));
                }
                if let (Some(p), Some(l)) = (number(&PEERS, &d), number(&LEECHERS, &d)) {
                    return Ok(Some(p - l));
                }
            }
        }
        Ok(self.default_seeders)
    }

    fn peers(&self, item: Node) -> Result<Option<i32>, String> {
        if self.eztv {
            if let Some(n) = single(item, "peers")? {
                return Ok(Some(cast(n)? as i32));
            }
        }
        if self.seeders_in_description {
            if let Some(d) = child_value(item, "description") {
                if let Some(p) = number(&PEERS, &d) {
                    return Ok(Some(p));
                }
                if let (Some(s), Some(l)) = (number(&SEEDERS, &d), number(&LEECHERS, &d)) {
                    return Ok(Some(s + l));
                }
            }
        }
        Ok(self.default_seeders)
    }

    fn size(&self, item: Node) -> Result<i64, String> {
        if self.eztv {
            if let Some(n) = single(item, "contentLength")? {
                return cast(n);
            }
        }
        let mut size = if self.enclosure_length {
            enclosure(item).map_or(0, |e| e.length)
        } else if self.size_in_description && child(item, "description").is_some() {
            parse_size(&child_value(item, "description").unwrap_or_default())
        } else {
            0
        };
        if size == 0 {
            if let Some(name) = self.size_element {
                if let Some(n) = single(item, name)? {
                    size = parse_size(&value(n));
                }
            }
        }
        if size == 0 {
            if let Some(d) = self.default_size.filter(|d| *d > 0.0) {
                return Ok((d * 1024f32 as f64 * 1024f32 as f64) as i64);
            }
        }
        Ok(size)
    }

    /// `ProcessItem`.
    fn item(&self, item: Node, url: &str) -> Result<Release, ItemError> {
        let mut r = Release::new(Protocol::Torrent);
        r.guid = Some(child_value(item, "guid").unwrap_or_else(uuid));
        r.title = Some(child_value(item, "title").unwrap_or_else(|| "Unknown".into()));
        r.description = child_value(item, "description");
        let date = child_value(item, "pubDate").unwrap_or_default();
        if date.trim().is_empty() {
            return Err(ItemError::Unsupported(
                "Each item in the RSS feed must have a pubDate element with a valid publish date.".into(),
            ));
        }
        r.publish_date =
            Some(parse_date(&date).ok_or_else(|| ItemError::Other(format!("Unable to parse {date}")))?);
        r.download_url = if self.enclosure_url {
            enclosure(item).and_then(|e| parse_url(e.url.as_deref(), url))
        } else {
            parse_url(child_value(item, "link").as_deref(), url)
        };
        if self.guid_info_url {
            r.info_url = parse_url(child_value(item, "guid").as_deref(), url);
        }
        r.comment_url = parse_url(child_value(item, "comments").as_deref(), url);
        r.categories = vec![std_cat("Other")];
        r.size = Some(self.size(item).map_err(|_| {
            ItemError::Other(format!(
                "Unable to parse size from: {}",
                r.title.clone().unwrap_or_default()
            ))
        })?);
        let download = r.download_url.clone();
        let magnet = self.magnet(item, download.as_deref()).map_err(ItemError::Other)?;
        let seeders = self.seeders(item).map_err(ItemError::Other)?;
        r.torrent = Some(Torrent {
            info_hash: self
                .info_hash(item, download.as_deref())
                .map_err(ItemError::Other)?,
            magnet_url: magnet,
            seeders,
            peers: self.peers(item).map_err(ItemError::Other)?,
            ..Torrent::default()
        });
        Ok(r)
    }
}

enum ItemError {
    /// `UnsupportedFeedException`: the whole feed fails.
    Unsupported(String),
    /// Any other: the item is left out.
    Other(String),
}

/// `Guid.NewGuid()` for an item without a guid.
fn uuid() -> String {
    let seed = format!(
        "{:?}{:?}",
        std::time::SystemTime::now(),
        std::thread::current().id()
    );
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

fn load(text: &str) -> Result<Document<'_>, ParseError> {
    read_xml(text).map_err(|e| ParseError::Other(e.to_string()))
}

/// `GetItems`: the channel's items.
fn items<'a>(doc: &'a Document<'a>) -> Vec<Node<'a, 'a>> {
    let root = doc.root_element();
    match child(root, "channel") {
        Some(channel) => channel
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item" && n.tag_name().namespace().is_none())
            .collect(),
        None => Vec::new(),
    }
}

// --- TorrentRssSettingsDetector

/// `IsEZTVFeed`.
fn is_eztv(text: &str) -> Result<bool, ParseError> {
    let doc = load(text)?;
    let root = doc.root_element();
    if root.lookup_namespace_uri(Some("torrent")) == Some(EZRSS_NS) {
        return Ok(true);
    }
    if text.contains("\"http://xmlns.ezrss.it/0.1/dtd/\"") && text.contains("<!DOCTYPE") {
        return Ok(true);
    }
    Ok(root
        .descendants()
        .any(|n| n.is_element() && n.lookup_namespace_uri(None) == Some(EZRSS_NS)))
}

impl TorrentRss {
    /// `ValidateReleases`.
    fn validate(releases: &[Release]) -> Result<(), String> {
        if releases.is_empty() {
            return Err("Empty feed, cannot check if feed is parsable.".into());
        }
        if releases
            .iter()
            .any(|r| r.title.as_deref().is_none_or(|t| t.trim().is_empty()))
        {
            return Err("Feed contains releases without title.".into());
        }
        let valid = |u: &Option<String>| {
            u.as_deref().is_some_and(|u| {
                !u.trim().is_empty()
                    && (u.starts_with("magnet:") || u.starts_with("http:") || u.starts_with("https:"))
            })
        };
        if releases.iter().any(|r| !valid(&r.download_url)) {
            return Err("Failed to find a valid download url in the feed.".into());
        }
        let guids: Vec<&String> = releases.iter().filter_map(|r| r.guid.as_ref()).collect();
        let mut distinct = guids.clone();
        distinct.sort();
        distinct.dedup();
        if distinct.len() != guids.len() {
            return Err("Feed contains releases with same guid, rejecting malformed rss feed.".into());
        }
        Ok(())
    }

    /// `ValidateReleaseSize`.
    fn validate_size(&self, releases: &[Release]) -> Result<(), String> {
        if !self.allow_zero_size && releases.iter().any(|r| r.size == Some(0)) {
            return Err("Feed doesn't contain the release content size.".into());
        }
        if releases
            .iter()
            .any(|r| r.size.is_some_and(|s| s != 0 && s < VALID_SIZE))
        {
            return Err(
                "Size of one or more releases lower than 2.0 MB, feed must contain release content size."
                    .into(),
            );
        }
        Ok(())
    }

    fn try_parse(parser: &Parser, r: &Response) -> Result<Vec<Release>, String> {
        parser
            .parse(r)
            .map_err(|e| format!("Unable to parse indexer: {}", e.message()))
    }

    /// `GetParserSettings` over the feed's answer.
    fn detect(&self, r: &Response) -> Result<Shape, String> {
        let text = clean_xml(&r.content());
        if is_eztv(&text).map_err(|e| e.message())? {
            let parsed = Self::try_parse(&Parser::ezrss(), r);
            if let Ok(releases) = parsed {
                if Self::validate(&releases).is_ok() && self.validate_size(&releases).is_ok() {
                    return Ok(Shape {
                        eztv: true,
                        ..Shape::default()
                    });
                }
            }
        }
        let mut parser = Parser {
            enclosure_url: true,
            enclosure_length: true,
            seeders_in_description: true,
            ..Parser::default()
        };
        let doc = load(&text).map_err(|e| e.message())?;
        let Some(first) = items(&doc).into_iter().next() else {
            return Err("Empty feed, cannot check if feed is parsable.".into());
        };
        if child(first, "enclosure").is_none() {
            parser.enclosure_url = false;
        }
        let shape = |p: &Parser| Shape {
            eztv: false,
            seeders_in_description: p.seeders_in_description,
            enclosure_url: p.enclosure_url,
            enclosure_length: p.enclosure_length,
            size_in_description: p.size_in_description,
            size_element: p.size_element,
        };
        let mut releases = Self::try_parse(&parser, r)?;
        Self::validate(&releases)?;
        if !releases
            .iter()
            .any(|r| r.torrent.as_ref().is_some_and(|t| t.seeders.is_some()))
        {
            parser.seeders_in_description = false;
        }
        let small = |rs: &[Release]| rs.iter().any(|r| r.size.unwrap_or(0) < VALID_SIZE);
        if !small(&releases) {
            return Ok(shape(&parser));
        }
        parser.enclosure_length = false;
        for name in ["size", "Size"] {
            parser.size_element = Some(name);
            releases = Self::try_parse(&parser, r)?;
            Self::validate(&releases)?;
            if !small(&releases) {
                return Ok(shape(&parser));
            }
        }
        parser.size_element = None;
        parser.size_in_description = true;
        releases = Self::try_parse(&parser, r)?;
        Self::validate(&releases)?;
        let big = releases
            .iter()
            .filter(|r| r.size.unwrap_or(0) >= VALID_SIZE)
            .count();
        if big > releases.len() / 2 {
            return Ok(shape(&parser));
        }
        parser.size_in_description = false;
        releases = Self::try_parse(&parser, r)?;
        Self::validate(&releases)?;
        self.validate_size(&releases)?;
        Ok(shape(&parser))
    }

    /// `TorrentRssParserFactory.GetParser`, the shape kept a week.
    fn parser(&self, r: &Response) -> Result<Parser, ParseError> {
        let cached = SHAPES
            .lock()
            .recover()
            .as_ref()
            .and_then(|m| m.get(&self.key).cloned())
            .filter(|(_, at)| at.elapsed() < SHAPE_TTL)
            .map(|(s, _)| s);
        let shape = match cached {
            Some(s) => s,
            None => {
                let s = self.detect(r).map_err(ParseError::Unsupported)?;
                SHAPES
                    .lock()
                    .recover()
                    .get_or_insert_with(HashMap::new)
                    .insert(self.key.clone(), (s.clone(), Instant::now()));
                s
            }
        };
        if shape.eztv {
            return Ok(Parser::ezrss());
        }
        Ok(Parser {
            seeders_in_description: shape.seeders_in_description,
            enclosure_url: shape.enclosure_url,
            enclosure_length: shape.enclosure_length,
            size_in_description: shape.size_in_description,
            size_element: shape.size_element,
            default_size: self.default_size,
            default_seeders: Some(1),
            ..Parser::default()
        })
    }
}

impl Site for TorrentRss {
    fn spec(&self) -> &Spec {
        &SPEC
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities {
            tv: params(&["q"]),
            movie: params(&["q"]),
            music: params(&["q"]),
            book: params(&["q"]),
            ..Capabilities::default()
        };
        map_all(&mut caps, &[("1", "Other", "")]);
        caps
    }

    /// `BuildPageableRssRequests`: the feed for an RSS search, nothing for
    /// another.
    fn requests(&self, c: &Criteria, _caps: &Capabilities) -> Chain {
        if !c.is_rss() {
            return Chain::default();
        }
        let mut r = util::indexer_request(self.base_url.trim().trim_end_matches('/'), Some(ACCEPT_RSS));
        if !self.cookie.trim().is_empty() {
            for (k, v) in cookie_header_to_pairs(&self.cookie) {
                r.set_cookie(&k, Some(v));
            }
        }
        Chain::single(r)
    }

    fn parse(
        &self,
        r: &Response,
        _caps: &Capabilities,
        _side: &mut Side,
    ) -> Result<Vec<Release>, ParseError> {
        self.parser(r)?.parse(r)
    }

    /// `TestConnection` forgets the cookies first.
    fn clears_cookies_on_test(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prowlarr::natives::testing;

    /// `BasicRssParserFixture.should_parse_size`, `should_not_parse_size`.
    #[test]
    fn sizes_read_as_the_rss_parser_reads_them() {
        for (text, size) in [
            ("5.64 GB", 6055903887),
            ("5.54 GiB", 5948529705),
            ("398.62 MiB", 417983365),
            ("7,162.1MB", 7510006170),
            ("162.1MB", 169974170),
            ("398.62 MB", 417983365),
            ("845 MB", 886046720),
            ("7,162,100.0KB", 7333990400),
            ("12341234", 12341234),
        ] {
            assert_eq!(parse_size(text), size, "{text}");
        }
        for text in ["100 Kbps", "100 Kb/s", " 12341234", "12341234 other"] {
            assert_eq!(parse_size(text), 0, "{text}");
        }
    }

    /// `BasicRssParserFixture.should_handle_relative_url`.
    #[test]
    fn relative_links_read_against_the_feed() {
        let answer = testing::response(
            "http://my.indexer.com/api?q=My+Favourite+Show",
            "",
            testing::unit_file("Rss/relative_urls.xml"),
        );
        let releases = Parser::default().parse(&answer).expect("the feed parses");
        assert_eq!(releases.len(), 1);
        assert_eq!(
            releases[0].comment_url.as_deref(),
            Some("http://my.indexer.com/details/123#comments")
        );
        assert_eq!(
            releases[0].download_url.as_deref(),
            Some("http://my.indexer.com/getnzb/123.nzb&i=782&r=123")
        );
    }

    #[test]
    fn magnets_give_their_hash_in_hex() {
        assert_eq!(
            magnet_hash("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=x").as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF01234567")
        );
        assert_eq!(
            magnet_hash("magnet:?xt=urn:btih:AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH").as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF01234567")
        );
    }
}
