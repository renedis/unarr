#!/usr/bin/env python3
"""Make the audio clips of Lidarr's tests (docs/phase-6-lidarr.md, decision 12).

    python3 -I scripts/music-clips.py [--out tests/fixtures/music]

Generated tones, a few seconds per track, in the formats the maintainer's
library has (MP3, FLAC, WMA, WavPack, M4A), tagged as MusicBrainz Picard
tags them with the ids of a release of the fixture (Franz Ferdinand,
"Remixes", tests/fixtures/lidarr/lidarr.db), and untagged; and shorter ones
tagged with releases the fixture does not have (`missing/`, issue #280).
Nothing in them comes from a real recording.

Encoders: ffmpeg (6.1: libmp3lame, flac, wmav2, wavpack, aac), named per
format below. Tags: mutagen 1.47.0 (scripts/music-clips-requirements.txt),
the library Picard itself writes with, so that the frames are the ones a
tagged download carries (UFID, TXXX, Vorbis comments, APEv2 items, ASF
descriptors, MP4 freeform atoms). The exact bytes depend on the encoders'
versions: the goldens of the original's reading are recorded from the
committed files, and are regenerated together with them.
"""

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

try:
    import mutagen
    from mutagen.apev2 import APEv2
    from mutagen.asf import ASF
    from mutagen.flac import FLAC
    from mutagen.id3 import ID3, TALB, TDOR, TDRC, TIT2, TMED, TPE1, TPE2, TPOS, TPUB, TRCK, TXXX, UFID, TCON, TYER, TDAT
    from mutagen.mp4 import MP4, MP4FreeForm
except ImportError:
    sys.exit("music-clips: mutagen is missing; pip install -r scripts/music-clips-requirements.txt")

MUTAGEN = "1.47.0"

# The release, as the fixture holds it.
ARTIST = "Franz Ferdinand"
ARTIST_ID = "aa7a2827-f74b-473c-bd79-03d065835cf7"
ALBUM = "Remixes"
ALBUM_ID = "9c03cd1a-4bde-30ca-b06a-e62dfc066b11"  # the release group
RELEASE_ID = "6157b318-0987-4f51-8d5c-b301b6fd6998"
TRACKS = [
    # title, recording id, release track id
    ("The Fallen (Ruined by Justice)", "81d260e3-995c-49be-b28b-6a5f82b084ec", "aeaf330e-ae4e-3df1-abf2-e659ea64d041"),
    ("I’m Your Villain (Remixed by Lindstrom)", "295d16bc-d21c-49b3-9795-2b83cfe5ac9a", "868bbc3e-9507-311b-b64f-07a5153ef3f1"),
    ("Do You Want To (Erol Alkan’s Glam Racket)", "e42610ac-c8f6-4302-9fa2-987c1410c2b6", "28b84b48-e8dd-3d7e-ac21-da5e948eee6f"),
    ("Outsiders (Remixed by Isolée)", "685ad532-33a1-403e-9790-2d800c72c64b", "5a2a700d-04da-3f72-907a-9db90d8957a6"),
]
SECONDS = 6
# The releases of `missing/`, none of them in the fixture: artist, album,
# year, artist id, release group id, release id, tracks (title, recording
# id); without ids where the names alone are to find it.
MISSING = {
    # An artist the library does not have, by its ids.
    "om": ("Alan Watts", "Om: The Sound of Hinduism", "2003", "26e149d7-98bb-4d47-aa14-2030b1824376",
           "08d8059e-343c-45d0-8755-c45ae721c4ca", "89054d83-3de3-424f-9826-676acfa1df19",
           [("Om", "55a6652b-69f6-4882-ab26-2744d5e94593"),
            ("Tambouras for Meditation", "aa64a1dd-acf1-42d2-850d-6ebe253c86db"),
            ("Readings From Hindu Scriptures", "b2544413-3884-46c0-a5ad-6b1f63700e27")]),
    # Another, by names.
    "there-she-goes": ("The La’s", "There She Goes", "1990", None, None, None,
                       [("There She Goes", None), ("Freedom Song", None), ("All by Myself", None)]),
    # An album the library does not have of an artist it has.
    "like-an-animal": ("The Glove", "Like an Animal", "1983", "bc91f8af-a6e5-46f3-b239-b5b1c390e535",
                       "d1934cfb-0a49-47ea-b6c1-e1af0685b549", "90df8b57-575a-44f9-bcaa-fa23ff1fd88b",
                       [("Like an Animal", "8dff8bfb-56c0-46c8-86ab-dc97d6c8cb05"),
                        ("Mouth to Mouth", "ba70bfa9-3315-4978-a4a4-3373d5366312")]),
    # The same by names, of an artist the scan before added.
    "listen-dream": ("Alan Watts", "Listen, Dream", "2019", None, None, None,
                     [("Listen", None), ("Dream", None), ("Listen (instrumental)", None), ("Dream (instrumental)", None)]),
    # For another root folder.
    "whale-city": ("WHALE CITY", "There She Goes", "2019", "ba73fa93-fbf0-4f54-8cf6-53edce40271f",
                   "397a8760-7a24-4657-a9b9-d1003d856d3b", "de1b09c8-487e-4e13-8ba4-37569a68fe13",
                   [("There She Goes", "4698dbd2-ee85-45e2-87ae-f3a1cbc45ead")]),
    # The metadata server fails: on the album looked up, on the artist to
    # add, on the album to add (tests/fixtures/metadata/README.md).
    "album-lookup-fails": ("Nobody at Home", "Unavailable", "2020", "11111111-1111-4111-8111-111111111111",
                           "22222222-2222-4222-8222-222222222222", "33333333-3333-4333-8333-333333333333",
                           [("Unavailable", "44444444-4444-4444-8444-444444444444")]),
    "artist-fails": ("Matt Lange", "There She Goes", "2014", "b7b19d40-b192-404b-8ba6-b32f11ada274",
                     "61a1ed62-8d66-49ca-97af-42190d4e49ec", "41c7fd33-0a72-417c-a9e7-7708969d00ae",
                     [("There She Goes", "b7b4e2fa-7f9d-475f-8660-6b3863536ec2"),
                      ("Falling Into Place", "8fe65757-9102-4082-8c4f-37dc0a20866a")]),
    # A name close to an album the library has ("Blue Sunshine"): the
    # server is not asked.
    "close-to-another": ("The Glove", "Blue Sunshine Sessions", "2006", None, None, None,
                         [("Rehearsal", None), ("Another Rehearsal", None)]),
    "album-fails": ("Alan Watts", "Life Is a Journey", "2021", None, None, None, [("Life Is a Journey", None)]),
}
# A chord per track, so that each clip has a fingerprint of its own.
CHORDS = [(220, 277, 330), (247, 311, 370), (262, 330, 392), (294, 370, 440)]


def tone(index: int, rate: int) -> list[str]:
    a, b, c = CHORDS[index]
    expr = f"0.3*sin(2*PI*{a}*t)+0.2*sin(2*PI*{b}*t*(1+0.01*sin(t)))+0.2*sin(2*PI*{c}*t)"
    return ["-f", "lavfi", "-i", f"aevalsrc={expr}:s={rate}:d={SECONDS}"]


def ffmpeg(index: int, out: Path, codec: list[str]) -> None:
    out.parent.mkdir(parents=True, exist_ok=True)
    # Lossless clips at 22.05 kHz, which keeps them small: their quality
    # does not depend on the rate.
    rate = 22050 if out.suffix in (".flac", ".wv") else 44100
    cmd = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *tone(index, rate), "-map_metadata", "-1", *codec, str(out)]
    subprocess.run(cmd, check=True)


def id3(path: Path, i: int, v2_version: int = 4) -> None:
    title, recording, track_id = TRACKS[i]
    t = ID3()
    t.add(TIT2(encoding=3, text=title))
    t.add(TPE1(encoding=3, text=ARTIST))
    t.add(TPE2(encoding=3, text=ARTIST))
    t.add(TALB(encoding=3, text=ALBUM))
    t.add(TRCK(encoding=3, text=f"{i + 1}/{len(TRACKS)}"))
    t.add(TPOS(encoding=3, text="1/1"))
    t.add(TMED(encoding=3, text="Digital Media"))
    t.add(TPUB(encoding=3, text="Domino"))
    t.add(TCON(encoding=3, text="Indie Rock"))
    if v2_version == 4:
        t.add(TDRC(encoding=3, text="2006-01-01"))
        t.add(TDOR(encoding=3, text="2006-01-01"))
    else:
        t.add(TYER(encoding=1, text="2006"))
        t.add(TDAT(encoding=1, text="0101"))
    for desc, value in [
        ("MusicBrainz Album Id", RELEASE_ID),
        ("MusicBrainz Artist Id", ARTIST_ID),
        ("MusicBrainz Album Artist Id", ARTIST_ID),
        ("MusicBrainz Release Group Id", ALBUM_ID),
        ("MusicBrainz Release Track Id", track_id),
        ("MusicBrainz Album Status", "official"),
        ("MusicBrainz Album Type", "ep"),
        ("MusicBrainz Album Release Country", "XW"),
    ]:
        t.add(TXXX(encoding=1 if v2_version == 3 else 3, desc=desc, text=value))
    t.add(UFID(owner="http://musicbrainz.org", data=recording.encode()))
    t.save(path, v2_version=v2_version, v1=0)


def missing(out: Path) -> None:
    for folder, (artist, album, year, artist_id, album_id, release_id, tracks) in MISSING.items():
        for i, (title, recording) in enumerate(tracks):
            path = out / folder / f"{i + 1:02}.mp3"
            ffmpeg(i, path, ["-t", "1", *MP3_CBR])
            t = ID3()
            t.add(TIT2(encoding=3, text=title))
            t.add(TPE1(encoding=3, text=artist))
            t.add(TPE2(encoding=3, text=artist))
            t.add(TALB(encoding=3, text=album))
            t.add(TRCK(encoding=3, text=f"{i + 1}/{len(tracks)}"))
            t.add(TPOS(encoding=3, text="1/1"))
            t.add(TDRC(encoding=3, text=year))
            if album_id:
                for desc, value in [
                    ("MusicBrainz Album Id", release_id),
                    ("MusicBrainz Artist Id", artist_id),
                    ("MusicBrainz Album Artist Id", artist_id),
                    ("MusicBrainz Release Group Id", album_id),
                ]:
                    t.add(TXXX(encoding=3, desc=desc, text=value))
                t.add(UFID(owner="http://musicbrainz.org", data=recording.encode()))
            t.save(path, v2_version=4, v1=0)


def common(i: int) -> dict[str, str]:
    title, recording, track_id = TRACKS[i]
    return {
        "TITLE": title,
        "ARTIST": ARTIST,
        "ALBUMARTIST": ARTIST,
        "ALBUM": ALBUM,
        "TRACKNUMBER": str(i + 1),
        "TRACKTOTAL": str(len(TRACKS)),
        "DISCNUMBER": "1",
        "DISCTOTAL": "1",
        "DATE": "2006-01-01",
        "ORIGINALDATE": "2006-01-01",
        "MEDIA": "Digital Media",
        "LABEL": "Domino",
        "GENRE": "Indie Rock",
        "RELEASECOUNTRY": "XW",
        "RELEASESTATUS": "official",
        "RELEASETYPE": "ep",
        "MUSICBRAINZ_ALBUMID": RELEASE_ID,
        "MUSICBRAINZ_ARTISTID": ARTIST_ID,
        "MUSICBRAINZ_ALBUMARTISTID": ARTIST_ID,
        "MUSICBRAINZ_RELEASEGROUPID": ALBUM_ID,
        "MUSICBRAINZ_TRACKID": recording,
        "MUSICBRAINZ_RELEASETRACKID": track_id,
    }


def vorbis(path: Path, i: int) -> None:
    f = FLAC(path)
    for k, v in common(i).items():
        f[k] = v
    f.save()


def ape(path: Path, i: int) -> None:
    c = common(i)
    t = APEv2()
    names = {
        "TITLE": "Title",
        "ARTIST": "Artist",
        "ALBUMARTIST": "Album Artist",
        "ALBUM": "Album",
        "DATE": "Year",
        "ORIGINALDATE": "Original Date",
        "MEDIA": "Media",
        "LABEL": "Label",
        "GENRE": "Genre",
    }
    for k, v in c.items():
        if k in names:
            t[names[k]] = v
        elif k.startswith("MUSICBRAINZ_") or k == "RELEASECOUNTRY":
            t[k] = v
    t["MUSICBRAINZ_ALBUMSTATUS"] = c["RELEASESTATUS"]
    t["MUSICBRAINZ_ALBUMTYPE"] = c["RELEASETYPE"]
    t["Track"] = f"{i + 1}/{len(TRACKS)}"
    t["Disc"] = "1/1"
    t.save(path)


def asf(path: Path, i: int) -> None:
    title, recording, track_id = TRACKS[i]
    f = ASF(path)
    f["Title"] = title
    f["Author"] = ARTIST
    f["WM/AlbumArtist"] = ARTIST
    f["WM/AlbumTitle"] = ALBUM
    f["WM/TrackNumber"] = str(i + 1)
    f["WM/PartOfSet"] = "1/1"
    f["WM/Year"] = "2006-01-01"
    f["WM/OriginalReleaseTime"] = "2006-01-01"
    f["WM/Media"] = "Digital Media"
    f["WM/Publisher"] = "Domino"
    f["WM/Genre"] = "Indie Rock"
    f["MusicBrainz/Album Id"] = RELEASE_ID
    f["MusicBrainz/Artist Id"] = ARTIST_ID
    f["MusicBrainz/Album Artist Id"] = ARTIST_ID
    f["MusicBrainz/Release Group Id"] = ALBUM_ID
    f["MusicBrainz/Track Id"] = recording
    f["MusicBrainz/Release Track Id"] = track_id
    f["MusicBrainz/Album Status"] = "official"
    f["MusicBrainz/Album Type"] = "ep"
    f["MusicBrainz/Album Release Country"] = "XW"
    f.save()


def mp4(path: Path, i: int) -> None:
    title, recording, track_id = TRACKS[i]
    f = MP4(path)
    f["\xa9nam"] = [title]
    f["\xa9ART"] = [ARTIST]
    f["aART"] = [ARTIST]
    f["\xa9alb"] = [ALBUM]
    f["trkn"] = [(i + 1, len(TRACKS))]
    f["disk"] = [(1, 1)]
    f["\xa9day"] = ["2006-01-01"]
    f["\xa9gen"] = ["Indie Rock"]
    free = {
        "MusicBrainz Album Id": RELEASE_ID,
        "MusicBrainz Artist Id": ARTIST_ID,
        "MusicBrainz Album Artist Id": ARTIST_ID,
        "MusicBrainz Release Group Id": ALBUM_ID,
        "MusicBrainz Track Id": recording,
        "MusicBrainz Release Track Id": track_id,
        "MusicBrainz Album Status": "official",
        "MusicBrainz Album Type": "ep",
        "MusicBrainz Album Release Country": "XW",
        "MEDIA": "Digital Media",
        "Original Date": "2006-01-01",
        "publisher": "Domino",
    }
    for k, v in free.items():
        f[f"----:com.apple.iTunes:{k}"] = [MP4FreeForm(v.encode())]
    f.save()


MP3_CBR = ["-c:a", "libmp3lame", "-b:a", "128k", "-ac", "1"]
MP3_VBR = ["-c:a", "libmp3lame", "-q:a", "0", "-ac", "1"]
FLAC16 = ["-c:a", "flac", "-sample_fmt", "s16", "-ac", "1"]
FLAC24 = ["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24", "-ac", "1"]
WMA = ["-c:a", "wmav2", "-b:a", "128k", "-ac", "1"]
WV = ["-c:a", "wavpack", "-sample_fmt", "s16p", "-ac", "1"]
M4A = ["-c:a", "aac", "-b:a", "128k", "-ac", "1"]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", type=Path, default=Path(__file__).resolve().parent.parent / "tests/fixtures/music")
    args = ap.parse_args()
    if mutagen.version_string != MUTAGEN:
        sys.exit(f"music-clips: mutagen {MUTAGEN} is pinned, {mutagen.version_string} is installed")
    if not shutil.which("ffmpeg"):
        sys.exit("music-clips: ffmpeg is missing")
    out: Path = args.out
    for sub in ("tagged", "untagged", "formats", "missing"):
        shutil.rmtree(out / sub, ignore_errors=True)
    # The release whole, tagged, in MP3 (ID3v2.4), and the same untagged.
    for i, (title, _, _) in enumerate(TRACKS):
        name = f"{ARTIST} - {ALBUM} - {i + 1:02} - {title}.mp3"
        ffmpeg(i, out / "tagged" / name, MP3_CBR)
        id3(out / "tagged" / name, i)
        ffmpeg(i, out / "untagged" / f"track{i + 1:02}.mp3", MP3_CBR)
    # The first track in every format and the variants the readers branch on.
    f = out / "formats"
    ffmpeg(0, f / "01-vbr.mp3", MP3_VBR)
    id3(f / "01-vbr.mp3", 0)
    ffmpeg(0, f / "01-id3v23.mp3", MP3_CBR)
    id3(f / "01-id3v23.mp3", 0, v2_version=3)
    ffmpeg(0, f / "01.flac", FLAC16)
    vorbis(f / "01.flac", 0)
    ffmpeg(0, f / "01-24bit.flac", FLAC24)
    vorbis(f / "01-24bit.flac", 0)
    ffmpeg(0, f / "01.wma", WMA)
    asf(f / "01.wma", 0)
    ffmpeg(0, f / "01.wv", WV)
    ape(f / "01.wv", 0)
    ffmpeg(0, f / "01.m4a", M4A)
    mp4(f / "01.m4a", 0)
    missing(out / "missing")
    for p in sorted(out.rglob("*")):
        if p.is_file() and p.suffix != ".md" and p.suffix != ".json":
            print(f"{p.relative_to(out)}  {p.stat().st_size}")


if __name__ == "__main__":
    main()
