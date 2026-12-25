//! An indexer's capabilities (`IndexerCapabilities`): the search modes and
//! parameters it takes and its categories; read from a Cardigann
//! definition, from the settings Newznab and Torznab store, or from a
//! `t=caps` answer (`NewznabCapabilitiesProvider`), and written as the
//! served `t=caps` answer.

use serde_json::{json, Value};

use super::categories::{self, CapabilitiesCategories, IndexerCategory};
use super::definitions::{CardigannDefinition, Modes};
use super::xml::Element;

pub const TV_PARAMS: &[&str] = &[
    "q", "season", "ep", "imdbId", "tvdbId", "rId", "tvMazeId", "traktId", "tmdbId", "doubanId", "genre",
    "year",
];
pub const MOVIE_PARAMS: &[&str] = &[
    "q",
    "imdbId",
    "tmdbId",
    "imdbTitle",
    "imdbYear",
    "traktId",
    "genre",
    "doubanId",
    "year",
];
pub const MUSIC_PARAMS: &[&str] = &["q", "album", "artist", "label", "year", "genre", "track"];
pub const BOOK_PARAMS: &[&str] = &["q", "title", "author", "publisher", "genre", "year"];

/// `Enum.TryParse(value, ignoreCase: true)` over one of the lists above:
/// the parameter's name as the API writes it.
pub fn param(names: &'static [&'static str], value: &str) -> Option<&'static str> {
    let value = value.trim();
    if let Ok(n) = value.parse::<usize>() {
        return names.get(n).copied();
    }
    names.iter().copied().find(|n| n.eq_ignore_ascii_case(value))
}

/// `IndexerCapabilities`.
#[derive(Debug, Clone)]
pub struct Capabilities {
    pub limits_max: Option<i32>,
    pub limits_default: Option<i32>,
    pub supports_raw_search: bool,
    pub search: Vec<String>,
    pub tv: Vec<String>,
    pub movie: Vec<String>,
    pub music: Vec<String>,
    pub book: Vec<String>,
    pub categories: CapabilitiesCategories,
    /// `Flags`: the release flags the indexer sets, which the served
    /// `t=caps` lists under `tags`.
    pub flags: Vec<super::release::Flag>,
}

impl Default for Capabilities {
    fn default() -> Self {
        Capabilities {
            limits_max: Some(100),
            limits_default: Some(100),
            supports_raw_search: false,
            search: vec!["q".into()],
            tv: Vec::new(),
            movie: Vec::new(),
            music: Vec::new(),
            book: Vec::new(),
            categories: CapabilitiesCategories::new(),
            flags: Vec::new(),
        }
    }
}

impl Capabilities {
    /// `ParseCardigannSearchModes`: each mode's parameters, in the file's
    /// order; the parameters read before an error are kept.
    pub fn parse_modes(&mut self, modes: Option<&Modes>) -> Result<(), String> {
        let modes = match modes {
            Some(m) if !m.is_empty() => m,
            _ => return Err("At least one search mode is required".into()),
        };
        if !modes.iter().any(|(k, _)| k == "search") {
            return Err("The search mode 'search' is mandatory".into());
        }
        for (mode, params) in modes {
            let (names, list): (&'static [&'static str], &mut Vec<String>) =
                match mode.as_str() {
                    "search" => {
                        match params.as_deref() {
                            Some([Some(q)]) if q == "q" => {}
                            _ => return Err(
                                "In search mode 'search' only 'q' parameter is supported and it's mandatory"
                                    .into(),
                            ),
                        }
                        self.search.push("q".into());
                        continue;
                    }
                    "tv-search" => (TV_PARAMS, &mut self.tv),
                    "movie-search" => (MOVIE_PARAMS, &mut self.movie),
                    "music-search" => (MUSIC_PARAMS, &mut self.music),
                    "book-search" => (BOOK_PARAMS, &mut self.book),
                    other => return Err(format!("Unsupported search mode: {other}")),
                };
            for p in params.iter().flatten() {
                let name = p
                    .as_deref()
                    .and_then(|p| param(names, p))
                    .ok_or_else(|| format!("Not supported {mode} param: {}", p.as_deref().unwrap_or("")))?;
                if list.iter().any(|x| x == name) {
                    return Err(format!("Duplicate {mode} param: {name}"));
                }
                list.push(name.to_string());
            }
        }
        Ok(())
    }

    /// The categories of a definition (`MapCardigannCategories`).
    pub fn add_cardigann_categories(&mut self, def: &CardigannDefinition) -> Result<(), String> {
        let Some(caps) = def.caps.as_ref() else {
            return Ok(());
        };
        for (key, value) in caps.categories.iter().flatten() {
            if let Some(cat) = value.as_deref().and_then(categories::by_name) {
                self.categories.add_mapping(key, &cat, None);
            }
        }
        for mapping in caps.categorymappings.iter().flatten() {
            let cat = match mapping.cat.as_deref() {
                Some(name) => match categories::by_name(name) {
                    Some(cat) => cat,
                    None => continue,
                },
                None => return Err("a category mapping has no category".into()),
            };
            let id = mapping.id.as_deref().unwrap_or("");
            self.categories.add_mapping(id, &cat, mapping.desc.as_deref());
        }
        Ok(())
    }

    /// `GetCapabilitiesFromSettings` of Newznab and Torznab: what the stored
    /// settings say of the site.
    pub fn from_stored(settings: &Value) -> Capabilities {
        let mut caps = Capabilities::default();
        let stored = &settings["capabilities"];
        let Some(cats) = stored.get("categories").and_then(Value::as_array) else {
            return caps;
        };
        for cat in cats {
            if let Ok(cat) = serde_json::from_value::<IndexerCategory>(cat.clone()) {
                let name = cat.name.clone().unwrap_or_default();
                caps.categories.add_mapping(&name, &cat, None);
            }
        }
        caps.supports_raw_search = stored["supportsRawSearch"].as_bool().unwrap_or(false);
        let list = |key: &str, names: &'static [&'static str], default: Vec<String>| match stored.get(key) {
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| match v {
                    Value::String(s) => param(names, s).map_or_else(|| s.clone(), str::to_string),
                    Value::Number(n) => n
                        .as_u64()
                        .and_then(|n| names.get(n as usize))
                        .map_or_else(|| n.to_string(), |s| s.to_string()),
                    other => other.to_string(),
                })
                .collect(),
            _ => default,
        };
        caps.search = list("searchParams", &["q"], vec!["q".into()]);
        caps.tv = list("tvSearchParams", TV_PARAMS, Vec::new());
        caps.movie = list("movieSearchParams", MOVIE_PARAMS, Vec::new());
        caps.music = list("musicSearchParams", MUSIC_PARAMS, Vec::new());
        caps.book = list("bookSearchParams", BOOK_PARAMS, Vec::new());
        caps
    }

    /// `IndexerCapabilityResource`.
    pub fn to_json(&self) -> Value {
        json!({
            "limitsMax": self.limits_max,
            "limitsDefault": self.limits_default,
            "categories": self.categories.tree(),
            "supportsRawSearch": self.supports_raw_search,
            "searchParams": self.search,
            "tvSearchParams": self.tv,
            "movieSearchParams": self.movie,
            "musicSearchParams": self.music,
            "bookSearchParams": self.book,
        })
    }
}

/// Whether `list` holds the parameter `name` (as the API writes it).
fn has(list: &[String], name: &str) -> bool {
    list.iter().any(|p| p == name)
}

impl Capabilities {
    pub fn search_available(&self) -> bool {
        !self.search.is_empty()
    }
    pub fn tv_available(&self) -> bool {
        !self.tv.is_empty()
    }
    pub fn movie_available(&self) -> bool {
        !self.movie.is_empty()
    }
    pub fn music_available(&self) -> bool {
        !self.music.is_empty()
    }
    pub fn book_available(&self) -> bool {
        !self.book.is_empty()
    }
    /// `TvSearch<Param>Available`.
    pub fn tv_has(&self, param: &str) -> bool {
        has(&self.tv, param)
    }
    /// `MovieSearch<Param>Available`.
    pub fn movie_has(&self, param: &str) -> bool {
        has(&self.movie, param)
    }
    /// `MusicSearch<Param>Available`.
    pub fn music_has(&self, param: &str) -> bool {
        has(&self.music, param)
    }
    /// `BookSearch<Param>Available`.
    pub fn book_has(&self, param: &str) -> bool {
        has(&self.book, param)
    }

    /// `NewznabCapabilitiesProvider.ParseCapabilities`: a `t=caps` answer.
    /// An `<error>` is returned as its code and description; a document
    /// that is not `caps` as `Err` with no code.
    pub fn parse_xml(xml: &str) -> Result<Capabilities, (Option<i64>, String)> {
        let doc = crate::indexers::rss::read_xml(xml).map_err(|e| (None, e.to_string()))?;
        if let Some(error) = doc.descendants().find(|n| n.has_tag_name("error")) {
            let code = error.attribute("code").and_then(|c| c.trim().parse().ok());
            return Err((code, error.attribute("description").unwrap_or("").to_string()));
        }
        let root = doc.root_element();
        if root.tag_name().name() != "caps" {
            return Err((None, "Unexpected XML".into()));
        }
        let mut caps = Capabilities::default();
        if let Some(limits) = root.children().find(|n| n.has_tag_name("limits")) {
            caps.limits_default = limits.attribute("default").and_then(|v| v.trim().parse().ok());
            caps.limits_max = limits.attribute("max").and_then(|v| v.trim().parse().ok());
        }
        if let Some(searching) = root.children().find(|n| n.has_tag_name("searching")) {
            let mode = |tag: &str, names: &'static [&'static str], list: &mut Vec<String>, keep: bool| {
                match searching.children().find(|n| n.has_tag_name(tag)) {
                    Some(n) if n.attribute("available") == Some("yes") => {
                        match n.attribute("supportedParams") {
                            Some(params) => {
                                if !keep {
                                    list.clear();
                                }
                                for p in params.split(',') {
                                    if let Some(name) = param(names, p) {
                                        if !has(list, name) {
                                            list.push(name.to_string());
                                        }
                                    }
                                }
                            }
                            None => *list = vec!["q".to_string()],
                        }
                    }
                    _ => list.clear(),
                }
            };
            mode("search", &["q"], &mut caps.search, true);
            if let Some(n) = searching.children().find(|n| n.has_tag_name("search")) {
                if n.attribute("available") == Some("yes") && n.attribute("supportedParams").is_some() {
                    caps.supports_raw_search = n.attribute("searchEngine") == Some("raw");
                }
            }
            mode("movie-search", MOVIE_PARAMS, &mut caps.movie, false);
            mode("tv-search", TV_PARAMS, &mut caps.tv, false);
            mode("audio-search", MUSIC_PARAMS, &mut caps.music, false);
            mode("book-search", BOOK_PARAMS, &mut caps.book, false);
        }
        if let Some(cats) = root.children().find(|n| n.has_tag_name("categories")) {
            for cat in cats.children().filter(|n| n.has_tag_name("category")) {
                let parent_name = cat.attribute("name").unwrap_or("");
                let Some(parent_id) = cat.attribute("id").and_then(|v| v.trim().parse::<i32>().ok()) else {
                    continue;
                };
                let mapped = categories::map_site_parent(parent_id, parent_name);
                for sub in cat.children().filter(|n| n.has_tag_name("subcat")) {
                    let sub_name = sub.attribute("name").unwrap_or("");
                    let Some(sub_id) = sub.attribute("id").and_then(|v| v.trim().parse::<i32>().ok()) else {
                        continue;
                    };
                    let mapped_sub = categories::map_site_child(&mapped, sub_id, sub_name);
                    caps.categories.add_mapping(
                        &sub_id.to_string(),
                        &mapped_sub,
                        Some(&format!("{parent_name}/{sub_name}")),
                    );
                }
                caps.categories
                    .add_mapping(&parent_id.to_string(), &mapped, Some(parent_name));
            }
        }
        Ok(caps)
    }

    /// `NewznabCapabilitiesSettings`: what Newznab and Torznab keep of the
    /// site's capabilities in their settings.
    pub fn to_stored(&self) -> Value {
        json!({
            "supportsRawSearch": self.supports_raw_search,
            "searchParams": self.search,
            "tvSearchParams": self.tv,
            "movieSearchParams": self.movie,
            "musicSearchParams": self.music,
            "bookSearchParams": self.book,
            "categories": self.categories.flat_list(false),
        })
    }

    /// `IndexerCapabilities.ToXml`: the served `t=caps`.
    pub fn to_xml(&self) -> String {
        let raw = |e: Element| {
            if self.supports_raw_search {
                e.attr("searchEngine", "raw")
            } else {
                e
            }
        };
        let mode = |tag: &str, available: bool, params: String| {
            raw(Element::new(tag)
                .attr("available", if available { "yes" } else { "no" })
                .attr("supportedParams", params))
        };
        let limits = (self.limits_default.is_some() || self.limits_max.is_some()).then(|| {
            Element::new("limits")
                .attr_opt("default", self.limits_default)
                .attr_opt("max", self.limits_max)
        });
        let music = self.supported_params(
            &self.music,
            &[
                ("album", "album"),
                ("artist", "artist"),
                ("label", "label"),
                ("track", "track"),
                ("year", "year"),
                ("genre", "genre"),
            ],
        );
        Element::new("caps")
            .child(Element::new("server").attr("title", "Prowlarr"))
            .child_opt(limits)
            .child(
                Element::new("searching")
                    .child(mode("search", self.search_available(), "q".into()))
                    .child(mode(
                        "tv-search",
                        self.tv_available(),
                        self.supported_params(
                            &self.tv,
                            &[
                                ("season", "season"),
                                ("ep", "ep"),
                                ("imdbId", "imdbid"),
                                ("tvdbId", "tvdbid"),
                                ("rId", "rid"),
                                ("tvMazeId", "tvmazeid"),
                                ("traktId", "traktid"),
                                ("tmdbId", "tmdbid"),
                                ("doubanId", "doubanid"),
                                ("genre", "genre"),
                                ("year", "year"),
                            ],
                        ),
                    ))
                    .child(mode(
                        "movie-search",
                        self.movie_available(),
                        self.supported_params(
                            &self.movie,
                            &[
                                ("imdbId", "imdbid"),
                                ("tmdbId", "tmdbid"),
                                ("traktId", "traktid"),
                                ("genre", "genre"),
                                ("doubanId", "doubanid"),
                                ("year", "year"),
                            ],
                        ),
                    ))
                    .child(mode("music-search", self.music_available(), music.clone()))
                    .child(mode("audio-search", self.music_available(), music))
                    .child(mode(
                        "book-search",
                        self.book_available(),
                        self.supported_params(
                            &self.book,
                            &[
                                ("title", "title"),
                                ("author", "author"),
                                ("publisher", "publisher"),
                                ("genre", "genre"),
                                ("year", "year"),
                            ],
                        ),
                    )),
            )
            .child(
                Element::new("categories").children(self.categories.tree_sorted().into_iter().map(|c| {
                    Element::new("category")
                        .attr("id", c.id)
                        .attr("name", c.name.clone().unwrap_or_default())
                        .children(c.sub_categories.iter().map(|s| {
                            Element::new("subcat")
                                .attr("id", s.id)
                                .attr("name", s.name.clone().unwrap_or_default())
                        }))
                })),
            )
            .child(
                Element::new("tags").children(
                    self.flags
                        .iter()
                        .map(|f| Element::new("tag").attr("name", f.0).attr("description", f.1)),
                ),
            )
            .document()
    }

    /// `Supported<Mode>SearchParams`: `q`, then each parameter the mode
    /// has, in the original's order.
    fn supported_params(&self, list: &[String], order: &[(&str, &str)]) -> String {
        let mut out = vec!["q"];
        for (name, written) in order {
            if has(list, name) {
                out.push(written);
            }
        }
        out.join(",")
    }

    /// The capabilities of the aggregate indexer, id 0 (`NewznabController`):
    /// `q` for every mode, `season` and `ep` for TV, every standard category.
    pub fn aggregate() -> Capabilities {
        let mut caps = Capabilities {
            tv: vec!["q".into(), "season".into(), "ep".into()],
            movie: vec!["q".into()],
            music: vec!["q".into()],
            book: vec!["q".into()],
            ..Capabilities::default()
        };
        for cat in categories::all() {
            caps.categories.add_mapping("1", &cat, None);
        }
        caps
    }
}
