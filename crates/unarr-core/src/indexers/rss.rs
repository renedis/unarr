//! Newznab and Torznab result feeds into [`ReleaseInfo`], after the
//! originals' `RssParser`, `NewznabRssParser` and `TorznabRssParser`.

use chrono::{DateTime, Utc};
use roxmltree::{Document, Node};

use crate::indexers::{IndexerError, IndexerKind};
use crate::model::Protocol;
use crate::net_date;
use crate::Personality;

pub const NEWZNAB_NS: &str = "http://www.newznab.com/DTD/2010/feeds/attributes/";
pub const TORZNAB_NS: &str = "http://torznab.com/schemas/2015/feed";
pub const NZB_MIME: &str = "application/x-nzb";
pub const TORRENT_MIME: &str = "application/x-bittorrent";
pub const MAGNET_MIME: &str = "application/x-bittorrent;x-scheme-handler/magnet";

/// Indexer flags, bit values as the originals' `IndexerFlags`.
pub mod flags {
    pub const FREELEECH: i64 = 1;
    pub const HALFLEECH: i64 = 2;
    pub const DOUBLE_UPLOAD: i64 = 4;
    pub const INTERNAL: i64 = 8;
    pub const SCENE: i64 = 16;
    pub const FREELEECH75: i64 = 32;
    pub const FREELEECH25: i64 = 64;
    pub const NUKED: i64 = 128;

    /// `Enum.TryParse<IndexerFlags>(names, ignoreCase)`: a number, or flag
    /// names separated by commas.
    pub fn from_names(text: &str) -> i64 {
        if let Ok(n) = text.trim().parse::<i64>() {
            return n;
        }
        text.split(',')
            .map(|name| match name.trim().to_ascii_lowercase().as_str() {
                "freeleech" | "g_freeleech" => FREELEECH,
                "halfleech" | "g_halfleech" => HALFLEECH,
                "doubleupload" | "g_doubleupload" => DOUBLE_UPLOAD,
                "internal" | "g_internal" => INTERNAL,
                "scene" | "g_scene" => SCENE,
                "freeleech75" | "g_freeleech75" => FREELEECH75,
                "freeleech25" | "g_freeleech25" => FREELEECH25,
                "nuked" => NUKED,
                _ => 0,
            })
            .fold(0, |acc, f| acc | f)
    }

    /// The same flags with Radarr's bits
    /// ([`crate::movies::quality::RADARR_INDEXER_FLAGS`]), which part from
    /// Sonarr's after the third.
    pub fn to_radarr(flags: i64) -> i64 {
        [
            (FREELEECH, 1),
            (HALFLEECH, 2),
            (DOUBLE_UPLOAD, 4),
            (INTERNAL, 32),
            (SCENE, 128),
            (FREELEECH75, 256),
            (FREELEECH25, 512),
            (NUKED, 2048),
        ]
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .fold(0, |acc, (_, radarr)| acc | radarr)
    }
}

/// One release as an indexer lists it (`ReleaseInfo` plus the `TorrentInfo`
/// fields, which are `None` for usenet). Serialised as JSON for the
/// pending releases table.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub guid: String,
    pub title: String,
    pub size: i64,
    pub download_url: Option<String>,
    pub info_url: Option<String>,
    pub comment_url: Option<String>,
    pub indexer_id: i64,
    pub indexer: String,
    pub indexer_priority: i64,
    pub season_search_maximum_single_episode_age: i64,
    pub protocol: Protocol,
    pub tvdb_id: i64,
    pub tv_rage_id: i64,
    pub imdb_id: Option<String>,
    /// Radarr reads it; Sonarr's releases leave it at 0.
    pub tmdb_id: i64,
    pub publish_date: DateTime<Utc>,
    pub languages: Vec<i64>,
    pub indexer_flags: i64,
    pub magnet_url: Option<String>,
    pub info_hash: Option<String>,
    pub seeders: Option<i64>,
    pub peers: Option<i64>,
    /// The `container` attribute some indexers list (`vob`, `iso`, `m2ts`).
    pub container: Option<String>,
    /// Why the release was held back, when it comes from the pending
    /// releases rather than an indexer.
    pub pending_release_reason: Option<crate::downloads::pending::PendingReleaseReason>,
}

impl Default for ReleaseInfo {
    fn default() -> Self {
        ReleaseInfo {
            guid: String::new(),
            title: String::new(),
            size: 0,
            download_url: None,
            info_url: None,
            comment_url: None,
            indexer_id: 0,
            indexer: String::new(),
            indexer_priority: 25,
            season_search_maximum_single_episode_age: 0,
            protocol: Protocol::Unknown,
            tvdb_id: 0,
            tv_rage_id: 0,
            imdb_id: None,
            tmdb_id: 0,
            publish_date: DateTime::<Utc>::UNIX_EPOCH,
            languages: Vec::new(),
            indexer_flags: 0,
            magnet_url: None,
            info_hash: None,
            seeders: None,
            peers: None,
            container: None,
            pending_release_reason: None,
        }
    }
}

impl ReleaseInfo {
    pub fn age_days(&self, now: DateTime<Utc>) -> i64 {
        (now - self.publish_date).num_days()
    }

    /// The flags as the release resource shows them. It reads them off
    /// `TorrentInfo`, so a usenet release shows none; the custom formats see
    /// the ones it has.
    pub fn torrent_flags(&self) -> i64 {
        match self.protocol {
            Protocol::Torrent => self.indexer_flags,
            _ => 0,
        }
    }
}

/// `<error code=.. description=..>` anywhere in the document.
pub fn check_error(doc: &Document, request_url: &str) -> Result<(), IndexerError> {
    let Some(error) = doc.descendants().find(|n| n.has_tag_name("error")) else {
        return Ok(());
    };
    let code: i64 = error.attribute("code").and_then(|c| c.parse().ok()).unwrap_or(0);
    let message = error.attribute("description").unwrap_or("").to_string();
    if (100..=199).contains(&code) {
        return Err(IndexerError::ApiKey(message));
    }
    if !request_url.contains("apikey=") && (message == "Missing parameter" || message.contains("apikey")) {
        return Err(IndexerError::ApiKey("Indexer requires an API key".into()));
    }
    if message == "Request limit reached" {
        return Err(IndexerError::RequestLimit("API limit reached".into()));
    }
    Err(IndexerError::Feed(message))
}

fn child_text<'a>(item: Node<'a, 'a>, name: &str) -> Option<&'a str> {
    item.children()
        .find(|n| n.has_tag_name(name))
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `newznab:attr` / `torznab:attr` values by name (case-insensitive), in order.
fn attrs<'a>(item: Node<'a, 'a>, ns: &str, name: &str) -> Vec<&'a str> {
    item.children()
        .filter(|n| n.tag_name().name() == "attr" && n.tag_name().namespace() == Some(ns))
        .filter(|n| n.attribute("name").is_some_and(|v| v.eq_ignore_ascii_case(name)))
        .filter_map(|n| n.attribute("value"))
        .collect()
}

fn attr<'a>(item: Node<'a, 'a>, ns: &str, name: &str) -> Option<&'a str> {
    attrs(item, ns, name).into_iter().next()
}

struct Enclosure<'a> {
    url: Option<&'a str>,
    mime: Option<&'a str>,
    length: i64,
}

fn enclosures<'a>(item: Node<'a, 'a>) -> Vec<Enclosure<'a>> {
    item.children()
        .filter(|n| n.has_tag_name("enclosure"))
        .map(|n| Enclosure {
            url: n.attribute("url"),
            mime: n.attribute("type"),
            length: n.attribute("length").and_then(|l| l.parse().ok()).unwrap_or(0),
        })
        .collect()
}

/// `RssParser.GetEnclosure` with the preferred mime types enforced.
fn preferred_enclosure<'a>(item: Node<'a, 'a>, preferred: &[&str]) -> Option<Enclosure<'a>> {
    let all = enclosures(item);
    if all.is_empty() {
        return None;
    }
    for mime in preferred {
        if let Some(pos) = all.iter().position(|e| e.mime == Some(*mime)) {
            return all.into_iter().nth(pos);
        }
    }
    None
}

/// An XML document as the originals read one: a `DOCTYPE` is no error.
pub(crate) fn read_xml(text: &str) -> Result<Document<'_>, roxmltree::Error> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    Document::parse_with_options(text, options)
}

/// `XElementExtensions.ParseDate`: what .NET reads as a date, else that
/// without the letters of a time zone at its end. A zone it does not know
/// ("EST") counts as UTC, as in the originals.
pub fn parse_date(text: &str) -> Option<DateTime<Utc>> {
    net_date::parse_utc(text).or_else(|| {
        let (rest, zone) = text.trim_end_matches('\n').rsplit_once(char::is_whitespace)?;
        let zoned = (2..=4).contains(&zone.len()) && zone.bytes().all(|b| b.is_ascii_uppercase());
        zoned.then(|| net_date::parse_utc(rest)).flatten()
    })
}

/// `RssParser.ParseUrl`: resolve against the request URL, as `HttpUri +` does.
pub(crate) fn parse_url(value: Option<&str>, request_url: &str) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    if value.starts_with("magnet:") {
        return Some(value.to_string());
    }
    match reqwest::Url::parse(value) {
        Ok(u) => Some(u.to_string()),
        Err(_) => reqwest::Url::parse(request_url)
            .ok()
            .and_then(|base| base.join(value).ok())
            .map(|u| u.to_string()),
    }
}

/// `RssParser.ParseSize`: "1.3 GB", "1,234 MiB", plain bytes.
pub fn parse_size(text: &str, binary_prefix_default: bool) -> i64 {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return text.parse().unwrap_or(0);
    }
    static SIZE_RE: crate::parser::netregex::Lazy =
        crate::net_regex!(r"(?<value>(?<!\.\d*)(?:\d+,)*\d+(?:\.\d{1,3})?)\W?(?<unit>[KMG]i?B)(?![\w/])");
    let Some(m) = SIZE_RE.captures(text) else {
        return 0;
    };
    let value: f64 = m
        .value("value")
        .unwrap_or("0")
        .replace(',', "")
        .parse()
        .unwrap_or(0.0);
    let unit = m.value("unit").unwrap_or("").to_lowercase();
    let (power, binary) = match unit.as_str() {
        "kb" => (1, binary_prefix_default),
        "mb" => (2, binary_prefix_default),
        "gb" => (3, binary_prefix_default),
        "kib" => (1, true),
        "mib" => (2, true),
        "gib" => (3, true),
        _ => return value as i64,
    };
    let prefix: f64 = if binary { 1024.0 } else { 1000.0 };
    (value * prefix.powi(power)).round() as i64
}

/// Parse a result feed. Items that fail individually are skipped, as the
/// originals log and skip them; an `<error>` or a feed of the other
/// protocol is an error for the whole page.
///
/// The languages and the flags an indexer names come out as the personality
/// numbers them: Sonarr and Radarr number both differently.
pub fn parse_feed(
    xml: &str,
    kind: IndexerKind,
    request_url: &str,
    personality: Personality,
) -> Result<Vec<ReleaseInfo>, IndexerError> {
    let cleaned = clean_xml(xml);
    let doc = read_xml(&cleaned).map_err(|e| IndexerError::Xml(e.to_string()))?;
    check_error(&doc, request_url)?;
    let root = doc.root_element();
    let Some(channel) = root.children().find(|n| n.has_tag_name("channel")) else {
        return Ok(Vec::new());
    };
    let items: Vec<Node> = channel.children().filter(|n| n.has_tag_name("item")).collect();
    let (ns, preferred): (&str, &[&str]) = match kind {
        IndexerKind::Newznab => (NEWZNAB_NS, &[NZB_MIME]),
        IndexerKind::Torznab => (TORZNAB_NS, &[TORRENT_MIME, MAGNET_MIME]),
    };

    // PostProcess: a feed whose enclosures are all of the other protocol
    // is a misconfigured indexer and yields nothing.
    let mut types: Vec<&str> = items
        .iter()
        .flat_map(|i| enclosures(*i).into_iter().filter_map(|e| e.mime))
        .collect();
    types.sort_unstable();
    types.dedup();
    if !types.is_empty() && !types.iter().any(|t| preferred.contains(t)) {
        let other: &[&str] = match kind {
            IndexerKind::Newznab => &[TORRENT_MIME, MAGNET_MIME],
            IndexerKind::Torznab => &[NZB_MIME],
        };
        if types.iter().any(|t| other.contains(t)) {
            tracing::warn!(
                url = request_url,
                found = types[0],
                "feed carries the other protocol's enclosures"
            );
            return Ok(Vec::new());
        }
        tracing::warn!(
            url = request_url,
            found = types[0],
            "feed carries unexpected enclosure types"
        );
    }

    let mut releases = Vec::new();
    for item in items {
        match parse_item(item, kind, ns, preferred, request_url, personality) {
            Ok(r) => releases.push(r),
            Err(IndexerError::UnsupportedFeed(m)) => return Err(IndexerError::UnsupportedFeed(m)),
            Err(e) => tracing::warn!(url = request_url, error = %e, "skipping feed item"),
        }
    }
    Ok(releases)
}

/// `XmlCleaner`: entities feeds get wrong, and characters XML forbids.
pub(crate) fn clean_xml(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    for c in xml.chars() {
        let keep = matches!(c, '\t' | '\n' | '\r')
            || ('\u{20}'..='\u{D7FF}').contains(&c)
            || ('\u{E000}'..='\u{FFFD}').contains(&c)
            || c > '\u{FFFF}';
        if keep {
            out.push(c);
        }
    }
    // Named HTML entities other than the five XML ones are not XML.
    static ENTITY_RE: crate::parser::netregex::Lazy = crate::net_regex!(r"&[a-z]+;");
    ENTITY_RE.replace_all_with(&out, |m| match m.whole() {
        "&amp;" | "&lt;" | "&gt;" | "&quot;" | "&apos;" => m.whole().to_string(),
        // An unknown name is not XML either: escape the ampersand so the
        // text survives as written rather than failing the whole page.
        other => html_entity(other)
            .map(|c| format!("&#{};", c as u32))
            .unwrap_or_else(|| format!("&amp;{}", &other[1..])),
    })
}

/// `WebUtility.HtmlDecode`: the character references and the named
/// entities a text still holds once read from the XML, decoded.
pub fn html_decode(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    static REFERENCE_RE: crate::parser::netregex::Lazy =
        crate::net_regex!(r"&(?:#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z]+);");
    REFERENCE_RE.replace_all_with(text, |m| {
        let whole = m.whole();
        let body = &whole[1..whole.len() - 1];
        let decoded = if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        } else if let Some(dec) = body.strip_prefix('#') {
            dec.parse::<u32>().ok().and_then(char::from_u32)
        } else {
            match body {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => html4_entity(body),
            }
        };
        decoded.map(String::from).unwrap_or_else(|| whole.to_string())
    })
}

/// The named entities `WebUtility.HtmlDecode` knows: HTML 4.01's, by
/// name without `&` and `;` (the five of XML apart).
fn html4_entity(name: &str) -> Option<char> {
    Some(match name {
        "AElig" => '\u{c6}',
        "Aacute" => '\u{c1}',
        "Acirc" => '\u{c2}',
        "Agrave" => '\u{c0}',
        "Alpha" => '\u{391}',
        "Aring" => '\u{c5}',
        "Atilde" => '\u{c3}',
        "Auml" => '\u{c4}',
        "Beta" => '\u{392}',
        "Ccedil" => '\u{c7}',
        "Chi" => '\u{3a7}',
        "Dagger" => '\u{2021}',
        "Delta" => '\u{394}',
        "ETH" => '\u{d0}',
        "Eacute" => '\u{c9}',
        "Ecirc" => '\u{ca}',
        "Egrave" => '\u{c8}',
        "Epsilon" => '\u{395}',
        "Eta" => '\u{397}',
        "Euml" => '\u{cb}',
        "Gamma" => '\u{393}',
        "Iacute" => '\u{cd}',
        "Icirc" => '\u{ce}',
        "Igrave" => '\u{cc}',
        "Iota" => '\u{399}',
        "Iuml" => '\u{cf}',
        "Kappa" => '\u{39a}',
        "Lambda" => '\u{39b}',
        "Mu" => '\u{39c}',
        "Ntilde" => '\u{d1}',
        "Nu" => '\u{39d}',
        "OElig" => '\u{152}',
        "Oacute" => '\u{d3}',
        "Ocirc" => '\u{d4}',
        "Ograve" => '\u{d2}',
        "Omega" => '\u{3a9}',
        "Omicron" => '\u{39f}',
        "Oslash" => '\u{d8}',
        "Otilde" => '\u{d5}',
        "Ouml" => '\u{d6}',
        "Phi" => '\u{3a6}',
        "Pi" => '\u{3a0}',
        "Prime" => '\u{2033}',
        "Psi" => '\u{3a8}',
        "Rho" => '\u{3a1}',
        "Scaron" => '\u{160}',
        "Sigma" => '\u{3a3}',
        "THORN" => '\u{de}',
        "Tau" => '\u{3a4}',
        "Theta" => '\u{398}',
        "Uacute" => '\u{da}',
        "Ucirc" => '\u{db}',
        "Ugrave" => '\u{d9}',
        "Upsilon" => '\u{3a5}',
        "Uuml" => '\u{dc}',
        "Xi" => '\u{39e}',
        "Yacute" => '\u{dd}',
        "Yuml" => '\u{178}',
        "Zeta" => '\u{396}',
        "aacute" => '\u{e1}',
        "acirc" => '\u{e2}',
        "acute" => '\u{b4}',
        "aelig" => '\u{e6}',
        "agrave" => '\u{e0}',
        "alefsym" => '\u{2135}',
        "alpha" => '\u{3b1}',
        "and" => '\u{2227}',
        "ang" => '\u{2220}',
        "aring" => '\u{e5}',
        "asymp" => '\u{2248}',
        "atilde" => '\u{e3}',
        "auml" => '\u{e4}',
        "bdquo" => '\u{201e}',
        "beta" => '\u{3b2}',
        "brvbar" => '\u{a6}',
        "bull" => '\u{2022}',
        "cap" => '\u{2229}',
        "ccedil" => '\u{e7}',
        "cedil" => '\u{b8}',
        "cent" => '\u{a2}',
        "chi" => '\u{3c7}',
        "circ" => '\u{2c6}',
        "clubs" => '\u{2663}',
        "cong" => '\u{2245}',
        "copy" => '\u{a9}',
        "crarr" => '\u{21b5}',
        "cup" => '\u{222a}',
        "curren" => '\u{a4}',
        "dArr" => '\u{21d3}',
        "dagger" => '\u{2020}',
        "darr" => '\u{2193}',
        "deg" => '\u{b0}',
        "delta" => '\u{3b4}',
        "diams" => '\u{2666}',
        "divide" => '\u{f7}',
        "eacute" => '\u{e9}',
        "ecirc" => '\u{ea}',
        "egrave" => '\u{e8}',
        "empty" => '\u{2205}',
        "emsp" => '\u{2003}',
        "ensp" => '\u{2002}',
        "epsilon" => '\u{3b5}',
        "equiv" => '\u{2261}',
        "eta" => '\u{3b7}',
        "eth" => '\u{f0}',
        "euml" => '\u{eb}',
        "euro" => '\u{20ac}',
        "exist" => '\u{2203}',
        "fnof" => '\u{192}',
        "forall" => '\u{2200}',
        "frac12" => '\u{bd}',
        "frac14" => '\u{bc}',
        "frac34" => '\u{be}',
        "frasl" => '\u{2044}',
        "gamma" => '\u{3b3}',
        "ge" => '\u{2265}',
        "hArr" => '\u{21d4}',
        "harr" => '\u{2194}',
        "hearts" => '\u{2665}',
        "hellip" => '\u{2026}',
        "iacute" => '\u{ed}',
        "icirc" => '\u{ee}',
        "iexcl" => '\u{a1}',
        "igrave" => '\u{ec}',
        "image" => '\u{2111}',
        "infin" => '\u{221e}',
        "int" => '\u{222b}',
        "iota" => '\u{3b9}',
        "iquest" => '\u{bf}',
        "isin" => '\u{2208}',
        "iuml" => '\u{ef}',
        "kappa" => '\u{3ba}',
        "lArr" => '\u{21d0}',
        "lambda" => '\u{3bb}',
        "lang" => '\u{2329}',
        "laquo" => '\u{ab}',
        "larr" => '\u{2190}',
        "lceil" => '\u{2308}',
        "ldquo" => '\u{201c}',
        "le" => '\u{2264}',
        "lfloor" => '\u{230a}',
        "lowast" => '\u{2217}',
        "loz" => '\u{25ca}',
        "lrm" => '\u{200e}',
        "lsaquo" => '\u{2039}',
        "lsquo" => '\u{2018}',
        "macr" => '\u{af}',
        "mdash" => '\u{2014}',
        "micro" => '\u{b5}',
        "middot" => '\u{b7}',
        "minus" => '\u{2212}',
        "mu" => '\u{3bc}',
        "nabla" => '\u{2207}',
        "nbsp" => '\u{a0}',
        "ndash" => '\u{2013}',
        "ne" => '\u{2260}',
        "ni" => '\u{220b}',
        "not" => '\u{ac}',
        "notin" => '\u{2209}',
        "nsub" => '\u{2284}',
        "ntilde" => '\u{f1}',
        "nu" => '\u{3bd}',
        "oacute" => '\u{f3}',
        "ocirc" => '\u{f4}',
        "oelig" => '\u{153}',
        "ograve" => '\u{f2}',
        "oline" => '\u{203e}',
        "omega" => '\u{3c9}',
        "omicron" => '\u{3bf}',
        "oplus" => '\u{2295}',
        "or" => '\u{2228}',
        "ordf" => '\u{aa}',
        "ordm" => '\u{ba}',
        "oslash" => '\u{f8}',
        "otilde" => '\u{f5}',
        "otimes" => '\u{2297}',
        "ouml" => '\u{f6}',
        "para" => '\u{b6}',
        "part" => '\u{2202}',
        "permil" => '\u{2030}',
        "perp" => '\u{22a5}',
        "phi" => '\u{3c6}',
        "pi" => '\u{3c0}',
        "piv" => '\u{3d6}',
        "plusmn" => '\u{b1}',
        "pound" => '\u{a3}',
        "prime" => '\u{2032}',
        "prod" => '\u{220f}',
        "prop" => '\u{221d}',
        "psi" => '\u{3c8}',
        "rArr" => '\u{21d2}',
        "radic" => '\u{221a}',
        "rang" => '\u{232a}',
        "raquo" => '\u{bb}',
        "rarr" => '\u{2192}',
        "rceil" => '\u{2309}',
        "rdquo" => '\u{201d}',
        "real" => '\u{211c}',
        "reg" => '\u{ae}',
        "rfloor" => '\u{230b}',
        "rho" => '\u{3c1}',
        "rlm" => '\u{200f}',
        "rsaquo" => '\u{203a}',
        "rsquo" => '\u{2019}',
        "sbquo" => '\u{201a}',
        "scaron" => '\u{161}',
        "sdot" => '\u{22c5}',
        "sect" => '\u{a7}',
        "shy" => '\u{ad}',
        "sigma" => '\u{3c3}',
        "sigmaf" => '\u{3c2}',
        "sim" => '\u{223c}',
        "spades" => '\u{2660}',
        "sub" => '\u{2282}',
        "sube" => '\u{2286}',
        "sum" => '\u{2211}',
        "sup" => '\u{2283}',
        "sup1" => '\u{b9}',
        "sup2" => '\u{b2}',
        "sup3" => '\u{b3}',
        "supe" => '\u{2287}',
        "szlig" => '\u{df}',
        "tau" => '\u{3c4}',
        "there4" => '\u{2234}',
        "theta" => '\u{3b8}',
        "thetasym" => '\u{3d1}',
        "thinsp" => '\u{2009}',
        "thorn" => '\u{fe}',
        "tilde" => '\u{2dc}',
        "times" => '\u{d7}',
        "trade" => '\u{2122}',
        "uArr" => '\u{21d1}',
        "uacute" => '\u{fa}',
        "uarr" => '\u{2191}',
        "ucirc" => '\u{fb}',
        "ugrave" => '\u{f9}',
        "uml" => '\u{a8}',
        "upsih" => '\u{3d2}',
        "upsilon" => '\u{3c5}',
        "uuml" => '\u{fc}',
        "weierp" => '\u{2118}',
        "xi" => '\u{3be}',
        "yacute" => '\u{fd}',
        "yen" => '\u{a5}',
        "yuml" => '\u{ff}',
        "zeta" => '\u{3b6}',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        _ => return None,
    })
}

fn html_entity(name: &str) -> Option<char> {
    Some(match name {
        "&nbsp;" => '\u{a0}',
        "&copy;" => '©',
        "&reg;" => '®',
        "&trade;" => '™',
        "&hellip;" => '…',
        "&mdash;" => '—',
        "&ndash;" => '–',
        "&lsquo;" => '‘',
        "&rsquo;" => '’',
        "&ldquo;" => '“',
        "&rdquo;" => '”',
        "&eacute;" => 'é',
        "&egrave;" => 'è',
        "&agrave;" => 'à',
        "&uuml;" => 'ü',
        "&ouml;" => 'ö',
        "&auml;" => 'ä',
        "&szlig;" => 'ß',
        "&ntilde;" => 'ñ',
        "&ccedil;" => 'ç',
        _ => return None,
    })
}

fn parse_item(
    item: Node<'_, '_>,
    kind: IndexerKind,
    ns: &str,
    preferred: &[&str],
    request_url: &str,
    personality: Personality,
) -> Result<ReleaseInfo, IndexerError> {
    let guid = child_text(item, "guid")
        .map(str::to_string)
        .unwrap_or_else(|| format!("unarr-{:x}", rand_guid()));
    let title = child_text(item, "title").unwrap_or("Unknown").to_string();
    let publish_date = match kind {
        IndexerKind::Newznab => attr(item, ns, "usenetdate")
            .and_then(parse_date)
            .or_else(|| child_text(item, "pubDate").and_then(parse_date)),
        IndexerKind::Torznab => child_text(item, "pubDate").and_then(parse_date),
    };
    let Some(publish_date) = publish_date else {
        if child_text(item, "pubDate").is_none() {
            return Err(IndexerError::UnsupportedFeed(
                "Each item in the RSS feed must have a pubDate element with a valid publish date.".into(),
            ));
        }
        return Err(IndexerError::Feed(format!(
            "Unable to parse {}",
            child_text(item, "pubDate").unwrap_or("")
        )));
    };
    let enclosure = preferred_enclosure(item, preferred);
    let mut download_url = parse_url(enclosure.as_ref().and_then(|e| e.url), request_url);
    if kind == IndexerKind::Torznab
        && download_url
            .as_deref()
            .is_none_or(|u| reqwest::Url::parse(u).is_err() && !u.starts_with("magnet:"))
    {
        download_url = parse_url(enclosures(item).first().and_then(|e| e.url), request_url);
    }
    let comments = child_text(item, "comments");
    let info_url = parse_url(comments.map(|c| c.trim_end_matches("#comments")), request_url);
    let comment_url = parse_url(comments, request_url);
    let size = attr(item, ns, "size")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| enclosure.as_ref().map(|e| e.length).unwrap_or(0));
    let languages = parse_languages(item, kind, ns, personality);
    let tvdb_id = attr(item, ns, "tvdbid").and_then(|v| v.parse().ok()).unwrap_or(0);
    let tv_rage_id = attr(item, ns, "rageid").and_then(|v| v.parse().ok()).unwrap_or(0);
    let imdb_id = attr(item, ns, "imdb")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .map(|v| format!("tt{v:07}"));

    let mut release = ReleaseInfo {
        guid,
        title,
        size,
        download_url,
        info_url,
        comment_url,
        indexer_id: 0,
        indexer: String::new(),
        indexer_priority: 25,
        season_search_maximum_single_episode_age: 0,
        protocol: match kind {
            IndexerKind::Newznab => Protocol::Usenet,
            IndexerKind::Torznab => Protocol::Torrent,
        },
        tvdb_id,
        tv_rage_id,
        imdb_id,
        tmdb_id: attr(item, ns, "tmdbid").and_then(|v| v.parse().ok()).unwrap_or(0),
        publish_date,
        languages,
        indexer_flags: 0,
        magnet_url: None,
        info_hash: None,
        seeders: None,
        peers: None,
        container: None,
        pending_release_reason: None,
    };

    match kind {
        IndexerKind::Newznab => {
            if attr(item, ns, "prematch") == Some("1") || attr(item, ns, "haspretime") == Some("1") {
                release.indexer_flags |= flags::SCENE;
            }
            if attr(item, ns, "nuked") == Some("1") {
                release.indexer_flags |= flags::NUKED;
            }
        }
        IndexerKind::Torznab => {
            // A missing attribute reads as an empty string in the originals
            // (`TryGetTorznabAttribute`), and the resource shows it so.
            release.info_hash = Some(attr(item, ns, "infohash").unwrap_or("").to_string());
            release.magnet_url = Some(attr(item, ns, "magneturl").unwrap_or("").to_string());
            if release.magnet_url.as_deref() == Some("") {
                if let Some(u) = release
                    .download_url
                    .as_deref()
                    .filter(|u| u.starts_with("magnet:"))
                {
                    release.magnet_url = Some(u.to_string());
                }
            }
            if release.info_hash.as_deref() == Some("") {
                if let Some(hash) = release
                    .magnet_url
                    .as_deref()
                    .and_then(crate::torrent::magnet_info_hash)
                {
                    release.info_hash = Some(hash);
                }
            }
            release.seeders = attr(item, ns, "seeders").and_then(|v| v.parse().ok());
            release.peers = attr(item, ns, "peers").and_then(|v| v.parse().ok()).or_else(|| {
                let s: Option<i64> = attr(item, ns, "seeders").and_then(|v| v.parse().ok());
                let l: Option<i64> = attr(item, ns, "leechers").and_then(|v| v.parse().ok());
                Some(s? + l?)
            });
            let factor =
                |name: &str| -> f64 { attr(item, ns, name).and_then(|v| v.parse().ok()).unwrap_or(1.0) };
            let down = factor("downloadvolumefactor");
            let up = factor("uploadvolumefactor");
            if down == 0.5 {
                release.indexer_flags |= flags::HALFLEECH;
            }
            if down == 0.75 {
                release.indexer_flags |= flags::FREELEECH25;
            }
            if down == 0.25 {
                release.indexer_flags |= flags::FREELEECH75;
            }
            if down == 0.0 {
                release.indexer_flags |= flags::FREELEECH;
            }
            if up == 2.0 {
                release.indexer_flags |= flags::DOUBLE_UPLOAD;
            }
            let tags = attrs(item, ns, "tag");
            if tags.iter().any(|t| t.eq_ignore_ascii_case("internal")) {
                release.indexer_flags |= flags::INTERNAL;
            }
            if tags.iter().any(|t| t.eq_ignore_ascii_case("scene")) {
                release.indexer_flags |= flags::SCENE;
            }
        }
    }
    release.indexer_flags = match (personality, kind) {
        (Personality::Radarr, _) => flags::to_radarr(release.indexer_flags),
        // Lidarr's Newznab parser reads no flags.
        (Personality::Lidarr, IndexerKind::Newznab) => 0,
        _ => release.indexer_flags,
    };
    Ok(release)
}

/// `GetLanguages`: `attr name="language"` values or `<language>` elements,
/// mapped by English name. A name that is not in the application's table
/// (`Unknown`, a code) says nothing, and leaves the languages of the title.
/// Newznab's parser takes several in one value, separated by commas;
/// Torznab's reads each value as one name.
fn parse_languages(item: Node<'_, '_>, kind: IndexerKind, ns: &str, personality: Personality) -> Vec<i64> {
    let mut values: Vec<String> = attrs(item, ns, "language")
        .into_iter()
        .map(str::to_string)
        .collect();
    if values.is_empty() {
        values = item
            .children()
            .filter(|n| n.has_tag_name("language"))
            .filter_map(|n| n.text())
            .map(str::to_string)
            .collect();
    }
    let by_name = match personality {
        Personality::Radarr => crate::movies::naming::language_by_name,
        _ => crate::quality::language_by_name,
    };
    match kind {
        IndexerKind::Newznab => values
            .iter()
            .flat_map(|v| v.split(','))
            .filter_map(|name| by_name(name.trim()))
            .collect(),
        IndexerKind::Torznab => values.iter().filter_map(|name| by_name(name)).collect(),
    }
}

fn rand_guid() -> u128 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish() as u128
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(kind: &str, name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/../../tests/fixtures/indexers/{kind}/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    #[test]
    fn parses_the_newznab_and_torznab_fixtures() {
        let url = "http://127.0.0.1:18989/newznab/api?t=tvsearch&apikey=k";
        let releases = parse_feed(
            &fixture("newznab", "rss.xml"),
            IndexerKind::Newznab,
            url,
            Personality::Sonarr,
        )
        .unwrap();
        assert_eq!(releases.len(), 9);
        let first = &releases[0];
        assert_eq!(first.title, "The.Pitt.S01E01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX");
        assert_eq!(first.size, 2684354560);
        assert_eq!(first.tvdb_id, 448176);
        assert_eq!(first.protocol, Protocol::Usenet);
        assert_eq!(
            first.download_url.as_deref(),
            Some("http://127.0.0.1:18989/newznab/download/a1f3c2d4e5b6a7c8d9e0f1a2b3c4d5e6.nzb")
        );
        assert_eq!(first.publish_date.to_rfc3339(), "2025-01-10T03:12:00+00:00");
        assert_eq!(
            first.info_url.as_deref(),
            Some("http://127.0.0.1:18989/newznab/details/a1f3c2d4e5b6a7c8d9e0f1a2b3c4d5e6")
        );

        let url = "http://127.0.0.1:18989/torznab/api?t=tvsearch&apikey=k";
        let torrents = parse_feed(
            &fixture("torznab", "rss.xml"),
            IndexerKind::Torznab,
            url,
            Personality::Sonarr,
        )
        .unwrap();
        assert_eq!(torrents.len(), 9);
        assert_eq!(torrents[0].seeders, Some(48));
        assert_eq!(torrents[0].peers, Some(52));
        assert_eq!(torrents[0].protocol, Protocol::Torrent);
        assert_eq!(torrents[0].info_hash.as_deref().map(str::len), Some(40));

        // A torrent feed read as Newznab yields nothing, with a warning.
        let crossed = parse_feed(
            &fixture("torznab", "rss.xml"),
            IndexerKind::Newznab,
            url,
            Personality::Sonarr,
        )
        .unwrap();
        assert!(crossed.is_empty());
        assert!(matches!(
            parse_feed(
                "<error code=\"100\" description=\"bad\"/>",
                IndexerKind::Newznab,
                url,
                Personality::Sonarr
            ),
            Err(IndexerError::ApiKey(_))
        ));
        assert!(matches!(
            parse_feed(
                "<error code=\"500\" description=\"Request limit reached\"/>",
                IndexerKind::Newznab,
                url,
                Personality::Sonarr
            ),
            Err(IndexerError::RequestLimit(_))
        ));
    }

    /// What Sonarr 4.0.20 and Radarr 7.1.2 read in the language an indexer
    /// names: each with its own table, and nothing in a name it lacks.
    #[test]
    fn the_languages_an_indexer_names_are_the_applications() {
        let read = |kind: IndexerKind, personality: Personality, value: &str| -> String {
            let (prefix, ns, mime) = match kind {
                IndexerKind::Newznab => ("newznab", NEWZNAB_NS, NZB_MIME),
                IndexerKind::Torznab => ("torznab", TORZNAB_NS, TORRENT_MIME),
            };
            let xml = format!(
                r#"<rss xmlns:{prefix}="{ns}"><channel><item><title>A.Title.2010.1080p.WEB-DL-GRP</title>
                <guid>1</guid><pubDate>Fri, 10 Jan 2025 03:12:00 +0000</pubDate>
                <enclosure url="http://indexer.example/get/1" length="1000" type="{mime}"/>
                <{prefix}:attr name="language" value="{value}"/></item></channel></rss>"#
            );
            let releases = parse_feed(&xml, kind, "http://indexer.example/api", personality).unwrap();
            assert_eq!(releases.len(), 1);
            releases[0]
                .languages
                .iter()
                .map(|id| match personality {
                    Personality::Radarr => crate::movies::quality::MovieLanguage::name_of(*id),
                    _ => crate::quality::Language::by_id(*id).name,
                })
                .collect::<Vec<_>>()
                .join("+")
        };
        for (value, sonarr, radarr) in [
            ("English", "English", "English"),
            ("GERMAN", "German", "German"),
            ("Ukrainian", "Ukrainian", "Ukrainian"),
            ("Arabic", "Arabic", "Arabic"),
            ("Hindi", "Hindi", "Hindi"),
            ("Thai", "Thai", "Thai"),
            ("Romanian", "Romanian", "Romanian"),
            (
                "Portuguese (Brazil)",
                "Portuguese (Brazil)",
                "Portuguese (Brazil)",
            ),
            ("Spanish (Latino)", "Spanish (Latino)", "Spanish (Latino)"),
            ("Slovenian", "Slovenian", "Slovenian"),
            ("Bengali", "", "Bengali"),
            ("Urdu", "", "Urdu"),
            ("Irish", "", "Irish"),
            ("Flemish", "Flemish", ""),
            ("Norwegian Nynorsk", "", "Norwegian"),
            ("Azerbaijani", "", ""),
            ("Original", "", ""),
            ("Any", "", ""),
            ("Unknown", "", ""),
            ("ger", "", ""),
        ] {
            for kind in [IndexerKind::Newznab, IndexerKind::Torznab] {
                assert_eq!(read(kind, Personality::Sonarr, value), sonarr, "{kind:?} {value}");
                assert_eq!(read(kind, Personality::Radarr, value), radarr, "{kind:?} {value}");
            }
        }
        // Several in one value, and spaces around a name.
        for (kind, personality, several, spaced) in [
            (
                IndexerKind::Newznab,
                Personality::Sonarr,
                "English+German",
                "German",
            ),
            (
                IndexerKind::Newznab,
                Personality::Radarr,
                "English+German",
                "German",
            ),
            (IndexerKind::Torznab, Personality::Sonarr, "", ""),
            (IndexerKind::Torznab, Personality::Radarr, "", "German"),
        ] {
            assert_eq!(read(kind, personality, "English, German"), several);
            assert_eq!(read(kind, personality, " German "), spaced);
        }
    }

    /// Each application's own bits, by the names it gives them.
    #[test]
    fn the_flags_an_indexer_names_are_the_applications() {
        let read = |kind: IndexerKind, personality: Personality, attributes: &str| -> i64 {
            let (prefix, ns, mime) = match kind {
                IndexerKind::Newznab => ("newznab", NEWZNAB_NS, NZB_MIME),
                IndexerKind::Torznab => ("torznab", TORZNAB_NS, TORRENT_MIME),
            };
            let attributes: String = attributes
                .split_whitespace()
                .filter_map(|a| a.split_once('='))
                .map(|(name, value)| format!(r#"<{prefix}:attr name="{name}" value="{value}"/>"#))
                .collect();
            let xml = format!(
                r#"<rss xmlns:{prefix}="{ns}"><channel><item><title>A.Title.2010.1080p.WEB-DL-GRP</title>
                <guid>1</guid><pubDate>Fri, 10 Jan 2025 03:12:00 +0000</pubDate>
                <enclosure url="http://indexer.example/get/1" length="1000" type="{mime}"/>
                {attributes}</item></channel></rss>"#
            );
            parse_feed(&xml, kind, "http://indexer.example/api", personality).unwrap()[0].indexer_flags
        };
        let radarr = |attributes: &str, kind: IndexerKind| {
            crate::movies::quality::indexer_flags_text(read(kind, Personality::Radarr, attributes))
        };
        for (attributes, bits, names) in [
            ("downloadvolumefactor=0", 1, "G_Freeleech"),
            ("downloadvolumefactor=0.5", 2, "G_Halfleech"),
            ("uploadvolumefactor=2", 4, "G_DoubleUpload"),
            ("tag=internal", 8, "G_Internal"),
            ("tag=scene", 16, "G_Scene"),
            ("downloadvolumefactor=0.25", 32, "G_Freeleech75"),
            ("downloadvolumefactor=0.75", 64, "G_Freeleech25"),
            (
                "downloadvolumefactor=0 tag=Internal tag=Scene",
                25,
                "G_Freeleech, G_Internal, G_Scene",
            ),
            ("downloadvolumefactor=1", 0, "0"),
        ] {
            assert_eq!(
                read(IndexerKind::Torznab, Personality::Sonarr, attributes),
                bits,
                "{attributes}"
            );
            assert_eq!(
                read(IndexerKind::Torznab, Personality::Lidarr, attributes),
                bits,
                "{attributes}"
            );
            assert_eq!(radarr(attributes, IndexerKind::Torznab), names, "{attributes}");
        }
        for (attributes, bits, names) in [
            ("prematch=1", 16, "G_Scene"),
            ("haspretime=1", 16, "G_Scene"),
            ("nuked=1", 128, "Nuked"),
            ("prematch=0", 0, "0"),
        ] {
            assert_eq!(
                read(IndexerKind::Newznab, Personality::Sonarr, attributes),
                bits,
                "{attributes}"
            );
            assert_eq!(
                read(IndexerKind::Newznab, Personality::Lidarr, attributes),
                0,
                "{attributes}"
            );
            assert_eq!(radarr(attributes, IndexerKind::Newznab), names, "{attributes}");
        }
    }

    /// Old feeds and capabilities name a DTD, which nobody fetches.
    #[test]
    fn a_doctype_is_no_error() {
        let feed = r#"<?xml version="1.0"?>
<!DOCTYPE rss PUBLIC "-//Netscape Communications//DTD RSS 0.91//EN" "http://my.netscape.com/publish/formats/rss-0.91.dtd">
<rss version="0.91"><channel><title>x</title></channel></rss>"#;
        let read = parse_feed(
            feed,
            IndexerKind::Newznab,
            "http://a.example/api",
            Personality::Sonarr,
        );
        assert!(read.is_ok_and(|releases| releases.is_empty()));
        let caps = r#"<!DOCTYPE caps SYSTEM "caps.dtd"><caps><limits max="60" default="25"/></caps>"#;
        let read = crate::indexers::caps::parse_caps(caps, "http://a.example/api").expect("the capabilities");
        assert_eq!(read.max_page_size, 60);
    }

    #[test]
    fn sizes_dates_and_magnets() {
        assert_eq!(parse_size("1.5 GB", true), 1610612736);
        assert_eq!(parse_size("1,024 MiB", false), 1073741824);
        assert_eq!(parse_size("12345", true), 12345);
        assert_eq!(parse_size("Size: 700 MB", false), 700_000_000);
        assert!(parse_date("Fri, 10 Jan 2025 03:12:00 +0000").is_some());
        assert!(parse_date("2025-01-10T03:12:00Z").is_some());
        assert!(parse_date("Fri, 10 Jan 2025 03:12:00 GMT").is_some());
        assert!(parse_date("Fri, 10 Jan 99999 03:12:00 +0000").is_none());
        assert_eq!(
            clean_xml("<a>Canci&oacute;n &amp; m&eacute;s</a>"),
            "<a>Canci&amp;oacute;n &amp; m&#233;s</a>"
        );
    }
}
