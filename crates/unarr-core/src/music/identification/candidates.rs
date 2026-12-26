//! Lidarr's `CandidateService`: the releases a group of files may be,
//! from the library by its tags or its fingerprints, or from the metadata
//! server.

use std::sync::Arc;

use super::grouping::is_various_artists;
use super::model::{
    most_common, AlbumInfo, ArtistRef, CandidateRelease, ExistingFile, LocalAlbumRelease, ReleaseInfo,
};
use crate::music::decision::mapping::{fuzzy_contains, fuzzy_match, inexact};
use crate::music::parser::{clean_artist_name, remove_after_dash, remove_brackets_and_contents};

/// One of the scores a title is matched by.
type Scorer<'a, T> = Box<dyn Fn(&T) -> f64 + 'a>;

/// What identification asks of the library.
pub trait Library {
    /// `GetReleaseByForeignReleaseId(id, checkRedirect: true)`.
    fn release_by_foreign_id(&self, id: &str) -> Option<Arc<ReleaseInfo>>;
    /// `GetReleasesByAlbum`.
    fn releases_by_album(&self, album_id: i64) -> Vec<Arc<ReleaseInfo>>;
    /// `GetAlbumsByArtistMetadataId`.
    fn albums_of_artist(&self, artist_metadata_id: i64) -> Vec<Arc<AlbumInfo>>;
    /// `GetAllArtists`.
    fn artists(&self) -> Vec<LibraryArtist>;
    /// `FindById(foreignArtistId)`.
    fn artist_by_foreign_id(&self, id: &str) -> Option<Arc<ArtistRef>>;
    /// `GetReleasesByRecordingIds`.
    fn releases_by_recording_ids(&self, ids: &[String]) -> Vec<Arc<ReleaseInfo>>;
    /// `GetFilesByAlbum`.
    fn files_by_album(&self, album_id: i64) -> Vec<ExistingFile>;
}

/// An artist of the library: its metadata, clean name and aliases.
#[derive(Debug, Clone)]
pub struct LibraryArtist {
    pub artist: Arc<ArtistRef>,
    pub clean_name: String,
    pub aliases: Vec<String>,
}

/// What identification asks of the metadata server (`ISearchForNewAlbum`):
/// the releases of the albums found, or an error the original logs and
/// reads as none (`SkyHookException`).
pub trait RemoteAlbums {
    /// Whether these files are to be looked up at all.
    fn asks_about(&self, _local: &LocalAlbumRelease) -> bool {
        true
    }
    fn search_by_mbid(&self, album_mbid: &str) -> Result<Vec<Arc<ReleaseInfo>>, String>;
    fn search_by_recording_ids(&self, ids: &[String]) -> Result<Vec<Arc<ReleaseInfo>>, String>;
    fn search(&self, album: &str, artist: &str) -> Result<Vec<Arc<ReleaseInfo>>, String>;
}

/// `IdentificationOverrides`.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub artist: Option<Arc<ArtistRef>>,
    pub album: Option<Arc<AlbumInfo>>,
    pub release: Option<Arc<ReleaseInfo>>,
}

fn by_release(
    library: &dyn Library,
    releases: Vec<Arc<ReleaseInfo>>,
    include_existing: bool,
) -> Vec<CandidateRelease> {
    let mut files: Vec<(i64, Vec<ExistingFile>)> = Vec::new();
    for r in &releases {
        if !files.iter().any(|(id, _)| *id == r.album_id) {
            let f = if include_existing {
                library.files_by_album(r.album_id)
            } else {
                Vec::new()
            };
            files.push((r.album_id, f));
        }
    }
    releases
        .into_iter()
        .map(|release| {
            let existing_tracks = files
                .iter()
                .find(|(id, _)| *id == release.album_id)
                .map(|(_, f)| f.clone())
                .unwrap_or_default();
            CandidateRelease {
                release,
                existing_tracks,
            }
        })
        .collect()
}

fn by_album(
    library: &dyn Library,
    local: &LocalAlbumRelease,
    album: &AlbumInfo,
    include_existing: bool,
) -> Vec<CandidateRelease> {
    let mut releases = library.releases_by_album(album.id);
    let n = local.track_count() as i64;
    // `OrderBy` is stable.
    releases.sort_by_key(|r| (n - r.track_count as i64).abs());
    by_release(library, releases, include_existing)
}

/// `AlbumService.GetCandidates(artistMetadataId, title)`.
pub fn album_candidates(library: &dyn Library, artist_metadata_id: i64, title: &str) -> Vec<Arc<AlbumInfo>> {
    let albums = library.albums_of_artist(artist_metadata_id);
    let clean_titles: Vec<String> = albums.iter().map(|a| clean_artist_name(&a.title)).collect();
    let clean = clean_artist_name(title);
    let no_brackets = clean_artist_name(&remove_brackets_and_contents(title));
    let no_dash = clean_artist_name(&remove_after_dash(title));
    let neither = clean_artist_name(&remove_after_dash(&remove_brackets_and_contents(title)));
    let indexed: Vec<usize> = (0..albums.len()).collect();
    let scorers: Vec<Scorer<'_, usize>> = vec![
        Box::new(|i: &usize| fuzzy_match(&clean_titles[*i], &clean)),
        Box::new(|i: &usize| fuzzy_match(&albums[*i].title, title)),
        Box::new(|i: &usize| fuzzy_match(&clean_titles[*i], &no_brackets)),
        Box::new(|i: &usize| fuzzy_match(&clean_titles[*i], &no_dash)),
        Box::new(|i: &usize| fuzzy_match(&clean_titles[*i], &neither)),
        Box::new(|i: &usize| fuzzy_contains(&clean, &clean_titles[*i])),
        Box::new(|i: &usize| fuzzy_contains(title, &albums[*i].title)),
    ];
    let mut out: Vec<Arc<AlbumInfo>> = Vec::new();
    for s in scorers {
        for i in inexact(&indexed, s, 0.70, 0.40) {
            if !out.iter().any(|a| a.id == albums[*i].id) {
                out.push(albums[*i].clone());
            }
        }
    }
    out
}

/// `ArtistService.GetCandidates(title)`.
pub fn artist_candidates(library: &dyn Library, title: &str) -> Vec<Arc<ArtistRef>> {
    let artists = library.artists();
    let clean = clean_artist_name(title);
    let starts_with_the = title.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("the "));
    let the_title = if starts_with_the {
        clean_artist_name(title.get(4..).unwrap_or_default())
    } else {
        format!("the{clean}")
    };
    let scorers: Vec<Scorer<'_, LibraryArtist>> = vec![
        Box::new(|a: &LibraryArtist| fuzzy_match(&a.clean_name, &clean)),
        Box::new(|a: &LibraryArtist| fuzzy_match(&a.artist.name, title)),
        Box::new(|a: &LibraryArtist| {
            a.aliases
                .iter()
                .chain(std::iter::once(&a.artist.name))
                .map(|x| fuzzy_match(&clean_artist_name(x), &clean))
                .fold(f64::MIN, f64::max)
        }),
        Box::new(|a: &LibraryArtist| fuzzy_match(&a.clean_name, &the_title)),
    ];
    let mut out: Vec<Arc<ArtistRef>> = Vec::new();
    for s in scorers {
        for a in inexact(&artists, s, 0.8, 0.2) {
            if !out.iter().any(|o| o.id == a.artist.id) {
                out.push(a.artist.clone());
            }
        }
    }
    out
}

fn by_artist(
    library: &dyn Library,
    local: &LocalAlbumRelease,
    artist: &ArtistRef,
    include_existing: bool,
) -> Vec<CandidateRelease> {
    let album_tag = most_common(
        local
            .local_tracks
            .iter()
            .map(|t| t.file_track_info.album_title.clone()),
    )
    .flatten()
    .unwrap_or_default();
    let mut out = Vec::new();
    if !album_tag.trim().is_empty() {
        for album in album_candidates(library, artist.id, &album_tag) {
            out.extend(by_album(library, local, &album, include_existing));
        }
    }
    out
}

fn general(
    library: &dyn Library,
    local: &LocalAlbumRelease,
    include_existing: bool,
) -> Vec<CandidateRelease> {
    let mut out = Vec::new();
    if is_various_artists(&local.local_tracks) {
        if let Some(va) = library.artist_by_foreign_id(super::calculator::VARIOUS_ARTIST_IDS[0]) {
            out.extend(by_artist(library, local, &va, include_existing));
        }
    }
    let artist_tag = most_common(
        local
            .local_tracks
            .iter()
            .map(|t| t.file_track_info.artist_title.clone()),
    )
    .flatten()
    .unwrap_or_default();
    if !artist_tag.trim().is_empty() {
        for artist in artist_candidates(library, &artist_tag) {
            out.extend(by_artist(library, local, &artist, include_existing));
        }
    }
    out
}

/// `GetDbCandidatesFromTags`.
pub fn db_candidates_from_tags(
    library: &dyn Library,
    local: &LocalAlbumRelease,
    overrides: &Overrides,
    include_existing: bool,
) -> Vec<CandidateRelease> {
    let mut release_ids: Vec<Option<String>> = Vec::new();
    for t in &local.local_tracks {
        if !release_ids.contains(&t.file_track_info.release_mbid) {
            release_ids.push(t.file_track_info.release_mbid.clone());
        }
    }
    let mut tag_release = None;
    let mut tag_candidate = None;
    if release_ids.len() == 1 {
        if let Some(id) = release_ids[0].as_deref().filter(|i| !i.trim().is_empty()) {
            tag_release = library.release_by_foreign_id(id);
            if let Some(r) = &tag_release {
                tag_candidate = Some(by_release(library, vec![r.clone()], include_existing));
            }
        }
    }
    if let Some(release) = &overrides.release {
        return by_release(library, vec![release.clone()], include_existing);
    }
    if let Some(album) = &overrides.album {
        if tag_release.as_ref().map(|r| r.album_id) == Some(album.id) {
            return tag_candidate.unwrap_or_default();
        }
        return by_album(library, local, album, include_existing);
    }
    if let Some(artist) = &overrides.artist {
        if tag_release.as_ref().map(|r| r.album.artist.id) == Some(artist.id) {
            return tag_candidate.unwrap_or_default();
        }
        return by_artist(library, local, artist, include_existing);
    }
    match tag_candidate {
        Some(c) => c,
        None => general(library, local, include_existing),
    }
}

fn recording_ids(local: &LocalAlbumRelease) -> Vec<String> {
    local
        .local_tracks
        .iter()
        .filter_map(|t| t.acoust_id_results.as_ref())
        .flatten()
        .cloned()
        .collect()
}

/// `GetDbCandidatesFromFingerprint`.
pub fn db_candidates_from_fingerprint(
    library: &dyn Library,
    local: &LocalAlbumRelease,
    overrides: &Overrides,
    include_existing: bool,
) -> Vec<CandidateRelease> {
    let ids = recording_ids(local);
    let mut releases = library.releases_by_recording_ids(&ids);
    if let Some(r) = &overrides.release {
        releases.retain(|x| x.id == r.id);
    } else if let Some(a) = &overrides.album {
        releases.retain(|x| x.album_id == a.id);
    } else if let Some(a) = &overrides.artist {
        releases.retain(|x| x.album.artist.id == a.id);
    }
    let n = local.track_count().max(1) as i64;
    let mut scored: Vec<(Arc<ReleaseInfo>, i64, i64)> = releases
        .into_iter()
        .map(|r| {
            let common = r
                .tracks
                .iter()
                .map(|t| &t.foreign_recording_id)
                .fold(Vec::<&String>::new(), |mut acc, id| {
                    if ids.contains(id) && !acc.contains(&id) {
                        acc.push(id);
                    }
                    acc
                })
                .len() as i64;
            // An integer division, as the original's: 0 or 1 and above.
            let proportion = common / n;
            let tc = r.track_count as i64;
            (r, tc, proportion)
        })
        .filter(|(_, _, p)| *p as f64 > 0.6)
        .collect();
    scored.sort_by(|a, b| (a.1 - n).abs().cmp(&(b.1 - n).abs()).then(b.2.cmp(&a.2)));
    by_release(
        library,
        scored.into_iter().take(10).map(|(r, _, _)| r).collect(),
        include_existing,
    )
}

/// `GetRemoteCandidates`.
pub fn remote_candidates(remote: &dyn RemoteAlbums, local: &LocalAlbumRelease) -> Vec<CandidateRelease> {
    if !remote.asks_about(local) {
        return Vec::new();
    }
    let mut album_ids: Vec<Option<String>> = Vec::new();
    for t in &local.local_tracks {
        if !album_ids.contains(&t.file_track_info.album_mbid) {
            album_ids.push(t.file_track_info.album_mbid.clone());
        }
    }
    let ids = recording_ids(local);
    let found = if album_ids.len() == 1 && album_ids[0].as_deref().is_some_and(|i| !i.trim().is_empty()) {
        remote.search_by_mbid(album_ids[0].as_deref().unwrap_or_default())
    } else if !ids.is_empty() {
        let mut distinct: Vec<String> = Vec::new();
        for i in ids {
            if !distinct.contains(&i) {
                distinct.push(i);
            }
        }
        remote.search_by_recording_ids(&distinct)
    } else {
        let artist = if is_various_artists(&local.local_tracks) {
            "Various Artists".to_string()
        } else {
            most_common(
                local
                    .local_tracks
                    .iter()
                    .map(|t| t.file_track_info.artist_title.clone()),
            )
            .flatten()
            .unwrap_or_default()
        };
        let album = most_common(
            local
                .local_tracks
                .iter()
                .map(|t| t.file_track_info.album_title.clone()),
        )
        .flatten()
        .unwrap_or_default();
        if artist.trim().is_empty() || album.trim().is_empty() {
            return Vec::new();
        }
        remote.search(&album, &artist)
    };
    let releases = found.unwrap_or_else(|e| {
        tracing::info!("Skipping album due to SkyHook error: {e}");
        Vec::new()
    });
    releases
        .into_iter()
        .map(|release| CandidateRelease {
            release,
            existing_tracks: Vec::new(),
        })
        .collect()
}
