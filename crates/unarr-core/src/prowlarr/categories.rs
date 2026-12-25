//! Newznab categories as Prowlarr builds them: the standard tree
//! (`NewznabStandardCategory`) and an indexer's mapping of its own
//! categories onto it (`IndexerCapabilitiesCategories`).

use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
use serde::{Deserialize, Serialize};

/// A category (`IndexerCategory`), as the API writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexerCategory {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub sub_categories: Vec<IndexerCategory>,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<IndexerCategory>, D::Error> {
    Ok(Option::<Vec<IndexerCategory>>::deserialize(d)?.unwrap_or_default())
}

impl IndexerCategory {
    pub fn new(id: i32, name: &str) -> IndexerCategory {
        IndexerCategory {
            id,
            name: Some(name.to_string()),
            description: None,
            sub_categories: Vec::new(),
        }
    }

    fn copy_without_sub_categories(&self) -> IndexerCategory {
        IndexerCategory {
            id: self.id,
            name: self.name.clone(),
            description: None,
            sub_categories: Vec::new(),
        }
    }

    /// `Contains`: this category or one of its subcategories, by id.
    fn contains(&self, id: i32) -> bool {
        self.id == id || self.sub_categories.iter().any(|c| c.id == id)
    }
}

/// The standard categories, in `NewznabStandardCategory.AllCats` order:
/// id, name, and the parent's id (none for a parent).
const STANDARD: &[(i32, &str, Option<i32>)] = &[
    (1000, "Console", None),
    (1010, "Console/NDS", Some(1000)),
    (1020, "Console/PSP", Some(1000)),
    (1030, "Console/Wii", Some(1000)),
    (1040, "Console/XBox", Some(1000)),
    (1050, "Console/XBox 360", Some(1000)),
    (1060, "Console/Wiiware", Some(1000)),
    (1070, "Console/XBox 360 DLC", Some(1000)),
    (1080, "Console/PS3", Some(1000)),
    (1090, "Console/Other", Some(1000)),
    (1110, "Console/3DS", Some(1000)),
    (1120, "Console/PS Vita", Some(1000)),
    (1130, "Console/WiiU", Some(1000)),
    (1140, "Console/XBox One", Some(1000)),
    (1180, "Console/PS4", Some(1000)),
    (2000, "Movies", None),
    (2010, "Movies/Foreign", Some(2000)),
    (2020, "Movies/Other", Some(2000)),
    (2030, "Movies/SD", Some(2000)),
    (2040, "Movies/HD", Some(2000)),
    (2045, "Movies/UHD", Some(2000)),
    (2050, "Movies/BluRay", Some(2000)),
    (2060, "Movies/3D", Some(2000)),
    (2070, "Movies/DVD", Some(2000)),
    (2080, "Movies/WEB-DL", Some(2000)),
    (2090, "Movies/x265", Some(2000)),
    (3000, "Audio", None),
    (3010, "Audio/MP3", Some(3000)),
    (3020, "Audio/Video", Some(3000)),
    (3030, "Audio/Audiobook", Some(3000)),
    (3040, "Audio/Lossless", Some(3000)),
    (3050, "Audio/Other", Some(3000)),
    (3060, "Audio/Foreign", Some(3000)),
    (4000, "PC", None),
    (4010, "PC/0day", Some(4000)),
    (4020, "PC/ISO", Some(4000)),
    (4030, "PC/Mac", Some(4000)),
    (4040, "PC/Mobile-Other", Some(4000)),
    (4050, "PC/Games", Some(4000)),
    (4060, "PC/Mobile-iOS", Some(4000)),
    (4070, "PC/Mobile-Android", Some(4000)),
    (5000, "TV", None),
    (5010, "TV/WEB-DL", Some(5000)),
    (5020, "TV/Foreign", Some(5000)),
    (5030, "TV/SD", Some(5000)),
    (5040, "TV/HD", Some(5000)),
    (5045, "TV/UHD", Some(5000)),
    (5050, "TV/Other", Some(5000)),
    (5060, "TV/Sport", Some(5000)),
    (5070, "TV/Anime", Some(5000)),
    (5080, "TV/Documentary", Some(5000)),
    (5090, "TV/x265", Some(5000)),
    (6000, "XXX", None),
    (6010, "XXX/DVD", Some(6000)),
    (6020, "XXX/WMV", Some(6000)),
    (6030, "XXX/XviD", Some(6000)),
    (6040, "XXX/x264", Some(6000)),
    (6045, "XXX/UHD", Some(6000)),
    (6050, "XXX/Pack", Some(6000)),
    (6060, "XXX/ImageSet", Some(6000)),
    (6070, "XXX/Other", Some(6000)),
    (6080, "XXX/SD", Some(6000)),
    (6090, "XXX/WEB-DL", Some(6000)),
    (7000, "Books", None),
    (7010, "Books/Mags", Some(7000)),
    (7020, "Books/EBook", Some(7000)),
    (7030, "Books/Comics", Some(7000)),
    (7040, "Books/Technical", Some(7000)),
    (7050, "Books/Other", Some(7000)),
    (7060, "Books/Foreign", Some(7000)),
    (8000, "Other", None),
    (8010, "Other/Misc", Some(8000)),
    (8020, "Other/Hashed", Some(8000)),
    (0, "Other", None),
    (20, "Other/Hashed", Some(0)),
    (10, "Other/Misc", Some(0)),
];

/// The parents, in `NewznabStandardCategory.ParentCats` order.
const PARENTS: &[i32] = &[1000, 2000, 3000, 4000, 5000, 6000, 7000, 8000, 0];

/// `NewznabStandardCategory.GetCatByName`: the first standard category of
/// that exact name.
pub fn by_name(name: &str) -> Option<IndexerCategory> {
    STANDARD
        .iter()
        .find(|(_, n, _)| *n == name)
        .map(|(id, n, _)| IndexerCategory::new(*id, n))
}

/// The standard category with that id.
pub fn by_id(id: i32) -> Option<IndexerCategory> {
    STANDARD
        .iter()
        .find(|(i, _, _)| *i == id)
        .map(|(id, n, _)| IndexerCategory::new(*id, n))
}

/// The ids below a standard parent.
pub fn sub_categories(parent: i32) -> impl Iterator<Item = i32> {
    STANDARD
        .iter()
        .filter(move |(_, _, p)| *p == Some(parent))
        .map(|(id, _, _)| *id)
}

/// `NewznabStandardCategory.AllCats`, in its order.
pub fn all() -> impl Iterator<Item = IndexerCategory> {
    STANDARD.iter().map(|(id, n, _)| IndexerCategory::new(*id, n))
}

/// `NewznabStandardCategory.ParentCats`, in its order.
fn parents() -> impl Iterator<Item = IndexerCategory> {
    PARENTS.iter().map(|&id| standard_parent(id))
}

fn name_of(c: &IndexerCategory) -> &str {
    c.name.as_deref().unwrap_or("")
}

/// `string.Contains(value, OrdinalIgnoreCase)`.
fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// The standard category a site's parent category of a `t=caps` answer is
/// mapped to (`NewznabCapabilitiesProvider.ParseCapabilities`): by name, by
/// id and a name that holds it, by a parent's name it holds, by id, else
/// `Other`.
pub fn map_site_parent(id: i32, name: &str) -> IndexerCategory {
    parents()
        .find(|c| name_of(c).eq_ignore_ascii_case(name))
        .or_else(|| all().find(|c| c.id == id && contains_ignore_case(name_of(c), name)))
        .or_else(|| parents().find(|c| contains_ignore_case(name, name_of(c))))
        .or_else(|| parents().find(|c| c.id == id))
        .unwrap_or_else(|| standard_parent(8000))
}

/// The standard category a site's subcategory is mapped to, under the
/// parent [`map_site_parent`] found: `<parent>/<name>`, by id,
/// `<parent>/Other` (but under `Other`), else `Other/Misc`.
pub fn map_site_child(parent: &IndexerCategory, id: i32, name: &str) -> IndexerCategory {
    let wanted = format!("{}/{name}", name_of(parent));
    all()
        .find(|c| name_of(c).eq_ignore_ascii_case(&wanted))
        .or_else(|| all().find(|c| c.id == id))
        .or_else(|| {
            (parent.id != 8000)
                .then(|| {
                    let other = format!("{}/Other", name_of(parent));
                    all().find(|c| name_of(c).eq_ignore_ascii_case(&other))
                })
                .flatten()
        })
        .unwrap_or_else(|| IndexerCategory::new(8010, "Other/Misc"))
}

fn is_parent(id: i32) -> bool {
    PARENTS.contains(&id)
}

/// The standard parent whose subcategories hold `id`.
fn standard_parent_of(id: i32) -> Option<i32> {
    PARENTS.iter().copied().find(|p| {
        STANDARD
            .iter()
            .any(|(i, _, parent)| *i == id && *parent == Some(*p))
    })
}

fn standard_parent(id: i32) -> IndexerCategory {
    by_id(id).unwrap_or_else(|| IndexerCategory::new(id, ""))
}

/// An indexer's categories (`IndexerCapabilitiesCategories`): the mapping
/// of its own categories and the tree of Newznab categories it builds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CapabilitiesCategories {
    /// Tracker category, its description, Newznab id.
    mappings: Vec<(String, Option<String>, i32)>,
    tree: Vec<IndexerCategory>,
}

impl CapabilitiesCategories {
    pub fn new() -> CapabilitiesCategories {
        CapabilitiesCategories::default()
    }

    /// `AddCategoryMapping`: map a tracker category onto a Newznab one; with
    /// a description, also add the tracker's own category, 100000 above its
    /// number (or above a hash of its text).
    pub fn add_mapping(&mut self, tracker: &str, category: &IndexerCategory, desc: Option<&str>) {
        self.mappings
            .push((tracker.to_string(), desc.map(str::to_string), category.id));
        self.add_to_tree(category);
        let Some(desc) = desc else {
            return;
        };
        let number = dotnet_int_parse(tracker).unwrap_or_else(|| {
            let hash = digest(&SHA1_FOR_LEGACY_USE_ONLY, tracker.as_bytes());
            let bytes = hash.as_ref();
            i32::from(u16::from_le_bytes([bytes[0], bytes[1]]))
        });
        let custom = IndexerCategory::new(number.wrapping_add(100_000), desc);
        self.mappings
            .push((tracker.to_string(), Some(desc.to_string()), custom.id));
        self.add_to_tree(&custom);
    }

    /// `GetTorznabCategoryTree()`, unsorted: in the order the categories
    /// came.
    pub fn tree(&self) -> &[IndexerCategory] {
        &self.tree
    }

    /// `GetTorznabCategoryTree(sorted: true)`: the standard categories by
    /// id, then the site's own by name, each with its subcategories by id.
    pub fn tree_sorted(&self) -> Vec<IndexerCategory> {
        let mut tree: Vec<IndexerCategory> = self
            .tree
            .iter()
            .map(|c| {
                let mut node = c.copy_without_sub_categories();
                node.sub_categories = c.sub_categories.clone();
                node.sub_categories.sort_by_key(|s| s.id);
                node
            })
            .collect();
        let key = |c: &IndexerCategory| {
            if c.id >= 100_000 {
                format!("zzz{}", c.name.as_deref().unwrap_or(""))
            } else {
                c.id.to_string()
            }
        };
        // `OrderBy` on strings, culture-aware; ids and names compare as text.
        tree.sort_by(|a, b| crate::collation::compare(&key(a), &key(b)));
        tree
    }

    /// `GetTorznabCategoryList`: the tree flattened, each parent followed
    /// by its subcategories.
    pub fn flat_list(&self, sorted: bool) -> Vec<IndexerCategory> {
        let tree = if sorted {
            self.tree_sorted()
        } else {
            self.tree.clone()
        };
        let mut out = Vec::new();
        for c in tree {
            out.push(c.copy_without_sub_categories());
            out.extend(c.sub_categories);
        }
        out
    }

    /// `ExpandTorznabQueryCategories`: each category asked for, and the
    /// subcategories of a parent among them.
    pub fn expand_query_categories(&self, query: &[i32]) -> Vec<i32> {
        let mut out: Vec<i32> = Vec::new();
        for &q in query {
            out.push(q);
            if q >= 100_000 {
                continue;
            }
            if let Some(parent) = self.tree.iter().find(|c| c.id == q) {
                out.extend(parent.sub_categories.iter().map(|c| c.id));
            }
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| seen.insert(*c));
        out
    }

    /// `MapTorznabCapsToTrackers`: the site's categories for those asked.
    pub fn map_to_trackers(&self, query: &[i32]) -> Vec<String> {
        let expanded = self.expand_query_categories(query);
        let mut out: Vec<String> = Vec::new();
        for (tracker, _, newznab) in &self.mappings {
            if expanded.contains(newznab) && !out.contains(tracker) {
                out.push(tracker.clone());
            }
        }
        out
    }

    /// `GetTrackerCategories`: the site's categories mapped onto a
    /// standard one, each once, in the order they were added.
    pub fn tracker_categories(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (tracker, _, newznab) in &self.mappings {
            if *newznab < 100_000 && !out.contains(tracker) {
                out.push(tracker.clone());
            }
        }
        out
    }

    /// `MapTrackerCatToNewznab`: the Newznab categories of a site's
    /// category, a standard one by its name, another by its id alone.
    pub fn map_tracker_to_newznab(&self, input: &str) -> Vec<IndexerCategory> {
        if input.trim().is_empty() {
            return Vec::new();
        }
        self.mappings
            .iter()
            .filter(|(tracker, _, _)| {
                !tracker.trim().is_empty() && tracker.to_lowercase() == input.to_lowercase()
            })
            .map(|(_, _, id)| {
                // The standard category itself, a parent with its children.
                standard_tree()
                    .into_iter()
                    .find(|c| c.id == *id)
                    .or_else(|| by_id(*id))
                    .unwrap_or(IndexerCategory {
                        id: *id,
                        name: None,
                        description: None,
                        sub_categories: Vec::new(),
                    })
            })
            .collect()
    }

    /// `MapTrackerCatDescToNewznab`: the Newznab categories of a site's
    /// category description, case ignored.
    pub fn map_tracker_desc_to_newznab(&self, desc: &str) -> Vec<IndexerCategory> {
        if desc.trim().is_empty() {
            return Vec::new();
        }
        self.mappings
            .iter()
            .filter(|(_, d, _)| {
                d.as_deref()
                    .is_some_and(|d| !d.trim().is_empty() && d.to_lowercase() == desc.to_lowercase())
            })
            .map(|(_, _, id)| {
                // As `MapTrackerCatToNewznab`: the standard category itself,
                // a parent with its children.
                standard_tree()
                    .into_iter()
                    .find(|c| c.id == *id)
                    .or_else(|| by_id(*id))
                    .unwrap_or(IndexerCategory {
                        id: *id,
                        name: None,
                        description: None,
                        sub_categories: Vec::new(),
                    })
            })
            .collect()
    }

    /// `SupportedCategories`: those asked for that the tree holds.
    pub fn supported(&self, query: &[i32]) -> Vec<i32> {
        self.tree
            .iter()
            .chain(self.tree.iter().flat_map(|c| c.sub_categories.iter()))
            .filter(|c| query.contains(&c.id))
            .map(|c| c.id)
            .collect()
    }

    /// `AddTorznabCategoryTree`.
    fn add_to_tree(&mut self, category: &IndexerCategory) {
        if is_parent(category.id) {
            if !self.tree.iter().any(|c| c.id == category.id) {
                self.tree.push(category.copy_without_sub_categories());
            }
            return;
        }
        let parent = standard_parent_of(category.id).or_else(|| {
            // A custom category numbered like a standard one goes under
            // the parent of its thousand.
            (category.id > 1000 && category.id < 10000)
                .then(|| PARENTS.iter().copied().find(|p| p / 1000 == category.id / 1000))
                .flatten()
        });
        match parent {
            Some(parent) => {
                if let Some(node) = self.tree.iter_mut().find(|c| c.id == parent) {
                    if !node.contains(category.id) {
                        node.sub_categories.push(category.clone());
                    }
                } else {
                    let mut node = standard_parent(parent).copy_without_sub_categories();
                    node.sub_categories.push(category.clone());
                    self.tree.push(node);
                }
            }
            None => self.tree.push(category.clone()),
        }
    }
}

/// `int.TryParse` with the default style: optional surrounding white space
/// and sign, decimal digits, within `i32`.
fn dotnet_int_parse(s: &str) -> Option<i32> {
    let t = s.trim();
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<i32>().ok()
}

/// `NewznabStandardCategory.ParentCats`, each with its subcategories, as
/// `GET /indexer/categories` answers.
pub fn standard_tree() -> Vec<IndexerCategory> {
    PARENTS
        .iter()
        .map(|&parent| {
            let mut cat = standard_parent(parent);
            cat.sub_categories = STANDARD
                .iter()
                .filter(|(_, _, p)| *p == Some(parent))
                .map(|(id, name, _)| IndexerCategory::new(*id, name))
                .collect();
            // The table lists `Other/Hashed` before `Other/Misc` under the
            // parent 0, for `GetCatByName`; the tree has them by id.
            cat.sub_categories.sort_by_key(|c| c.id);
            cat
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_categories_sit_100000_above_the_trackers() {
        let mut cats = CapabilitiesCategories::new();
        cats.add_mapping("100", &by_name("Audio").unwrap(), Some("Audio"));
        cats.add_mapping("102", &by_name("Audio/Audiobook").unwrap(), Some("Audio Books"));
        let ids: Vec<i32> = cats.tree().iter().map(|c| c.id).collect();
        assert_eq!(ids, [3000, 100100, 100102]);
        assert_eq!(cats.tree()[0].sub_categories[0].id, 3030);
    }

    #[test]
    fn a_text_tracker_category_is_numbered_by_its_hash() {
        let mut cats = CapabilitiesCategories::new();
        cats.add_mapping("movies", &by_name("Movies").unwrap(), Some("Movies"));
        let id = cats.tree()[1].id;
        assert!((100_000..165_536).contains(&id));
    }
}
