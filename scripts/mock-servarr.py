#!/usr/bin/env python3
"""Stand-ins for the services Unarr talks to, answering from the fixture tree.

One process, one port, several services told apart by path prefix:

    /newznab/api      a Newznab indexer   (tests/fixtures/indexers/newznab/)
    /torznab/api      a Torznab indexer   (tests/fixtures/indexers/torznab/)
    /newznab/download/<guid>.nzb, /torznab/download/<guid>.torrent
    /movies/newznab/..., /movies/torznab/...   the same two with movie
                      feeds (tests/fixtures/indexers/movies/), for Radarr
    /movies/empty/api a Newznab indexer that has caps and no release at all
    /music/newznab/..., /music/torznab/..., /music/empty/api   the same three
                      with music feeds (tests/fixtures/indexers/music/), for Lidarr
    /sabnzbd/api          SABnzbd 4.4       (api key below, or ma_username=mock&ma_password=mock)
    /nzbget/jsonrpc       NZBGet 24         (basic auth mock:mock)
    /qbittorrent/api/v2/  qBittorrent 5.1   (Bearer api key, or the login form mock/mock)
    /transmission/rpc     Transmission 4.0  (basic auth mock:mock, X-Transmission-Session-Id)
    /identity, /library/sections[/<id>/refresh]   a Plex Media Server (X-Plex-Token below)
    /discord/api/webhooks/<id>/<token>            a Discord webhook (any POST is accepted)
    /webhook              a generic webhook target (any method, any body)

`make golden` starts it and registers these services in the real Sonarr
running on the fixture copy, so the goldens for searches, grabs and the
queue come from the oracle and the exact requests the original sends are
captured in the log (`--log`, one JSON object per line). The Rust crate
`unarr-mock` serves the same files with the same rules for the tests.

Routing, by the `t` query parameter (missing files answer `empty.xml`):

    t=caps                                caps.xml
    t=tvsearch&tvdbid=N&season=S&ep=E     tvsearch-tvdbid{N}-S{S}E{E}.xml
    t=tvsearch&tvdbid=N&season=S          tvsearch-tvdbid{N}-S{S}.xml
    t=tvsearch&tvdbid=N                   tvsearch-tvdbid{N}.xml
    (rid= and tvmazeid= likewise, with the `rid` and `tvmazeid` prefixes)
    t=tvsearch|search&q=TEXT[&season&ep]  search-{slug(TEXT)}[-S{S}[E{E}]].xml
    t=tvsearch with no q and no id        rss.xml
    t=movie&tmdbid=N[&imdbid=M]           movie-tmdbid{N}.xml
    t=movie&imdbid=M                      movie-imdbid{M}.xml
    t=movie with no id                    rss.xml
    t=music&artist=A&album=B              music-{slug(A)}-{slug(B)}.xml
    t=music&artist=A                      music-{slug(A)}.xml
    t=music with no artist                rss.xml
    offset=N>0                            the same name with `-offset{N}`, else empty.xml

`slug` lower-cases, replaces every run of non-alphanumerics with `-` and
trims. An `apikey` other than 0123456789abcdef0123456789abcdef gets the
Newznab `100` error. Downloads come from `nzb/` and `torrent/` next to the
XML, or are synthesised when the file is missing.

The download clients keep their queues in memory, as the real ones answer
their proxies: adding returns an id, listing shows the item downloading with
nothing done, removing drops it. Tests move items along through control
endpoints the real clients do not have:

    POST /mock/reset                                   forget every item
    POST /mock/<client>/complete?id=<download id>      the item finished and is in history / seeding
    POST /mock/<client>/fail?id=<download id>          the item failed (usenet: in history as failed)

`<client>` is sabnzbd, nzbget, qbittorrent or transmission. The ids are the
ones the client reported when adding (SABnzbd nzo id, NZBGet drone id,
torrent info hash); `title=<release title>` selects by title instead, for
the ids the application makes up (NZBGet's drone id).

Completing an item also puts real files where the client says they are, so
the application that polls the mock can import them: `--downloads DIR` is
the directory the clients report (`/downloads` by default, which the golden
recorder creates for real), and `complete` copies a clip from
`tests/fixtures/media/` into `<reported folder>/<title>.mkv`. `clip=<name>`
picks the clip (`episode` by default; `episode-dual`, `sample`), and
`extras=<clip>:<relative name>,...` adds more files under the folder, with
`{title}` replaced by the item's title (`extras=sample:Sample/{title}.sample.mkv`).
`music=<folder>[,<folder>/<file>...]` copies Lidarr's audio clips from
`tests/fixtures/music/` instead, under their own names: a whole folder
(`music=tagged`) or single files (`music=formats/01.flac`).

The Plex, Discord and webhook stand-ins keep every request they receive,
with method, path, query, the headers that matter and the parsed body:

    GET  /mock/notifications                           what the notification targets received
    POST /mock/notifications/clear                     forget them
    POST /mock/plex/sections?movies=<path>             report the movie section there (none: back to --movies)

Plex answers one TV section whose location is `--tv DIR` (`/tv` by default,
the Sonarr fixture's root folder) and one movie section at `--movies DIR`
(`/movies`, the Radarr fixture's) and one music section at `--music DIR`
(`/music`, the Lidarr fixture's), accepts the token `mock-plex-token` and rejects
any other with 401, as a real server does.

A removal that asks for the data to go (SABnzbd `del_files=1`, NZBGet
`GroupFinalDelete`, qBittorrent `deleteFiles=true`, Transmission
`delete-local-data`) deletes the item's folder, as the real clients do. Two
more control endpoints put files on disk for the disk-scan and drop-folder
flows, under the downloads, TV, movies or music directory only:

    POST /mock/fs/write?path=<absolute>&clip=<name>   copy a clip there (parents created)
    POST /mock/fs/write?path=<absolute>&music=<folder>/<file>   the same with an audio clip
    POST /mock/fs/remove?path=<absolute>              delete that file or folder

A run can also bring feeds of its own (scripts/compare-unusual-data.py):

    POST /mock/feeds?name=<name>                      keep the body under that name
    http://<name>.feeds/api                           through the proxy: an indexer that answers it to every
                                                      search, whatever the key: caps.xml for t=caps, nothing
                                                      past the first page. A host each, since the originals
                                                      wait between two requests to one
    http://<name>.feeds/                              the body as it is (a list to import);
                                                      one kept under <name>/<path> answers that path,
                                                      and a path that ends in .nzb is an NZB

Metadata upstreams. The originals call Skyhook, the Servarr services, XEM
and TheTVDB's artwork host (Sonarr), api.radarr.video, the Servarr services
and TMDB's image host (Radarr) over HTTPS at fixed addresses, so the mock is
also an HTTP proxy for them. The fixture scripts start the recording
original with the mock as its proxy from the first request
(`HTTPS_PROXY`/`HTTP_PROXY`, the loopback and `*.invalid` left direct)
and with the mock's certificate as the only one it trusts
(`SSL_CERT_FILE`); a request list may also set the proxy in the
original's settings, with certificate validation off, as the metadata
lists do. Every `CONNECT` to one of METADATA_HOSTS (or INDEXER_HOSTS, the
Prowlarr fixture's indexers) is answered with TLS
on `--tls-cert`/`--tls-key`, and the requests inside the tunnel are
served as if they had come for `/<host><path>`. Unarr's tests ask for
`/<host><path>` directly. A `CONNECT` to any other host, or a plain
proxy request for one, is refused at once with a 403 and logged
(`connect <host> refused`, `proxy <host> refused`): nothing leaves the
machine while goldens are recorded, and nothing waits on a host outside
it.

    /<host>/<path>?<query>   tests/fixtures/metadata/<host>/<path>[/<slug(query)>].json
                             (a `.status` file next to it holds a status other than 200)
    /artworks.thetvdb.com/…  an image from tests/fixtures/metadata/artwork/, by cover type
    /image.tmdb.org/…        the same; TMDB's paths name no cover type, so the poster
    /services.sonarr.tv/v1/time, /radarr.servarr.com/v1/time  the current time, not a recording
    /services.sonarr.tv/…, /radarr.servarr.com/…  named without the query, which
                             only says which original asks (version, OS,
                             runtime): one recording for every version
    /api.radarr.video/v1/movie/changed?since=…  one recording whatever the moment

A missing file answers 404, unless `--record-metadata` is given: then the
request is sent to the real host with the client's own user agent and
the answer is stored under that name before it is served; a host that
does not answer, or answers with a server error, leaves the file missing
and the request answered 404. Images are never fetched: the stand-ins are
small images of the originals' sizes.

    scripts/mock-servarr.py --listen 127.0.0.1:18989 --fixtures tests/fixtures --log .cache/mock-requests.jsonl

The applications Prowlarr syncs (milestone 5e). `--forward <host>=<addr:port>`
makes a plain proxy request for `<host>` go on to a running application
(the real Sonarr or Radarr, the recording Prowlarr itself), its answer
relayed as it came; the exchanges with the hosts of `--forward` other
than `--forward-quiet` ones are kept and read back with `GET
/mock/exchanges` (`/mock/exchanges/clear` forgets them). `--lidarr
<host>` plays a Lidarr for Prowlarr's `LidarrV1Proxy`, written from
Lidarr's own classes (there is no Lidarr fixture before phase 6): its
indexers in memory, the schema of
`tests/fixtures/prowlarr/sync/lidarr-indexer-schema.json`, a test that
passes and reports Lidarr's version; its exchanges are kept the same way.
"""

from __future__ import annotations

import argparse
import base64
import shutil
import threading
import uuid
import datetime
import hashlib
import http.server
import json
import re
import socketserver
import ssl
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

API_KEY = "0123456789abcdef0123456789abcdef"
PLEX_TOKEN = "mock-plex-token"
PLEX_VERSION = "1.41.0.8992-8e6b099a8"

# Where the download clients say their files are, and where Plex says the TV
# and movie libraries are; real directories when the goldens are recorded.
DOWNLOADS = "/downloads"
TV = "/tv"
MOVIES = "/movies"
MUSIC = "/music"
# The movie section's location as Plex reports it, when a recording moves
# it away from MOVIES (`POST /mock/plex/sections?movies=<path>`).
PLEX_MOVIES = None
# The applications a plain proxy request is passed on to (`--forward`),
# those whose exchanges are not kept, and the hosts the fake Lidarr answers.
FORWARDS: dict[str, tuple[str, int]] = {}
QUIET_FORWARDS: set[str] = set()
LIDARR_HOSTS: set[str] = set()
LIDARR_VERSION = "2.14.5.4836"
# The clips `complete` copies into the download folders.
MEDIA = Path("tests/fixtures/media")
# Lidarr's audio clips (tests/fixtures/music/README.md).
MUSIC_CLIPS = Path("tests/fixtures/music")


def dl(rest: str = "") -> str:
    """A path under the downloads directory the clients report."""
    return DOWNLOADS + rest

ERROR_100 = '<?xml version="1.0" encoding="UTF-8"?>\n<error code="100" description="Incorrect user credentials"/>\n'
EMPTY_RSS = (
    '<?xml version="1.0" encoding="UTF-8"?>\n'
    '<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom" '
    'xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">\n'
    "<channel><title>Fixture</title><newznab:response offset=\"0\" total=\"0\"/></channel></rss>\n"
)


def log(msg: str) -> None:
    print(f"[mock] {msg}", file=sys.stderr, flush=True)


def slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


# The HTTPS hosts the originals fetch metadata and artwork from.
METADATA_HOSTS = (
    "skyhook.sonarr.tv",
    "services.sonarr.tv",
    "thexem.info",
    "artworks.thetvdb.com",
    "api.simkl.com",
    # Radarr's: its metadata server, the Servarr services and TMDB's images.
    "api.radarr.video",
    "radarr.servarr.com",
    "image.tmdb.org",
    # Prowlarr's: the Servarr services. Its definitions server,
    # indexers.prowlarr.com, is refused on purpose: the original then reads
    # the definitions of its data folder, the fixture's pinned copy.
    "prowlarr.servarr.com",
    # Lidarr's: its metadata server, the Servarr services and the cover
    # image hosts its metadata answers name, and AcoustID, answered by
    # fingerprint from hand-made answers (see `acoustid` below).
    "api.lidarr.audio",
    "api.acoustid.org",
    "lidarr.servarr.com",
    "imagecache.lidarr.audio",
    "images.lidarr.audio",
    "coverartarchive.org",
    "assets.fanart.tv",
)
# The Newznab and Torznab indexers of the Prowlarr fixture, at the hosts
# its anonymised settings keep (decision 4 of docs/phase-5-prowlarr.md: the
# mock is the proxy, the indexers' addresses stay the original's). Each
# answers as the fixture indexer of its kind, `movies/<kind>` for `t=movie`,
# with its RSS for a `t=search` with no query, whatever the API key, except
# `badkey`, which gets the error 100. A file under
# `indexers/hosts/<host>/` wins over its kind's (`scripts/memory-peak.py`
# gives each host releases of its own there). Its
# `CONNECT` is answered with TLS like a metadata host's; Mularr, on the LAN,
# is plain HTTP through the proxy.
INDEXER_HOSTS = {
    "api.nzbgeek.info": "newznab",
    "nzbfinder.ws": "newznab",
    "api.nzbplanet.net": "newznab",
    "api.althub.co.za": "newznab",
    "www.miatrix.com": "newznab",
    "ninjacentral.co.za": "newznab",
    "www.usenet-crawler.com": "newznab",
    "www.nzbnoob.com": "newznab",
    "drunkenslug.com": "newznab",
    "treasure-maps.com": "newznab",
    "therarbg.com": "torznab",
    "torznab.invalid": "torznab",
}
# The trackers of the Prowlarr fixture (milestone 5c): their pages, the
# FlareSolverr solver and the Cloudflare challenge are described by
# `prowlarr/trackers/routes.json` under the fixtures, which unarr-mock reads
# too, so that both mocks answer alike. Loaded by `main`.
TRACKERS: dict = {"routes": [], "protected": [], "solver": {}}


def load_trackers(base: Path) -> dict:
    """`routes.json`, with the routes and guarded hosts of the files its
    `include` lists (relative to it) appended in order."""
    routes = base / "routes.json"
    if not routes.is_file():
        return {"routes": [], "protected": [], "solver": {}}
    table = json.loads(routes.read_text(encoding="utf-8"))
    for name in table.get("include", []):
        more = json.loads((base / name).read_text(encoding="utf-8"))
        table["routes"] = table.get("routes", []) + more.get("routes", [])
        table["protected"] = table.get("protected", []) + more.get("protected", [])
    return table


def tracker_hosts() -> set[str]:
    return {r["host"] for r in TRACKERS["routes"]}


def glob_match(pattern: str, path: str) -> bool:
    """`*` matches any run of characters, `/` included."""
    return re.fullmatch(".*".join(re.escape(p) for p in pattern.split("*")), path) is not None


def request_cookies(headers) -> dict[str, str]:
    jar: dict[str, str] = {}
    for value in headers.get_all("Cookie") or []:
        for part in value.split(";"):
            name, _, val = part.strip().partition("=")
            if name:
                jar[name] = val
    return jar


# The hosts that serve images: answered with a stand-in, never fetched.
ARTWORK_HOSTS = ("artworks.thetvdb.com", "image.tmdb.org", "imagecache.lidarr.audio", "images.lidarr.audio", "coverartarchive.org", "assets.fanart.tv")
# The Servarr services, whose `v1/time` is answered with the clock and
# whose other answers are named without the query.
SERVICES_HOSTS = ("services.sonarr.tv", "radarr.servarr.com", "prowlarr.servarr.com", "lidarr.servarr.com")
# The end of the hosts of the feeds a run brings (`POST /mock/feeds`).
FEEDS = ".feeds"
# Hosts whose fixtures are hand-made: a request for a missing one is never
# passed on, since it would carry an account's token.
NEVER_RECORDED = ("api.simkl.com",)


def metadata_name(path: str, query: str) -> str:
    """The fixture name, relative to `metadata/<host>/`, for a path and query."""
    name = path.strip("/") or "index"
    # The movies changed since a moment: the moment is the clock's, and one
    # recording answers for all of them.
    if name == "v1/movie/changed":
        return name
    if query:
        name += "/" + (slug(urllib.parse.unquote_plus(query)) or "query")
    return name


# Which stand-in image a TheTVDB artwork path gets, by the folder its
# kind names; the first match wins.
ARTWORK_KINDS = (
    ("clearlogo", "clearlogo.png"),
    ("clearart", "clearlogo.png"),
    ("poster", "poster.jpg"),
    ("background", "fanart.jpg"),
    ("fanart", "fanart.jpg"),
    ("banner", "banner.jpg"),
    ("graphical", "banner.jpg"),
    ("screencap", "screenshot.jpg"),
    ("episode", "screenshot.jpg"),
    ("photo", "headshot.jpg"),
    ("actor", "headshot.jpg"),
)


def artwork_file(path: str) -> str:
    lowered = path.lower()
    for marker, name in ARTWORK_KINDS:
        if marker in lowered:
            return name
    return "poster.jpg"


def result_file(q: dict[str, str]) -> str:
    """The fixture file name a Newznab/Torznab query maps to (rules above)."""
    t = q.get("t", "")
    if t == "caps":
        return "caps.xml"
    season, ep = q.get("season"), q.get("ep")
    suffix = ""
    if season:
        suffix += f"-S{season}"
        if ep:
            suffix += f"E{ep}"
    name = None
    if t == "music":
        # Lidarr's searches: by artist, and album when it names one; its
        # RSS names neither.
        if q.get("artist"):
            name = f"music-{slug(q['artist'])}"
            if q.get("album"):
                name += f"-{slug(q['album'])}"
    elif t == "movie":
        # Radarr's searches: by TMDB id, else by IMDb id; its RSS has neither.
        for key in ("tmdbid", "imdbid"):
            if q.get(key):
                name = f"movie-{key}{q[key]}"
                break
    else:
        for key in ("tvdbid", "rid", "tvmazeid", "imdbid"):
            if q.get(key):
                name = f"tvsearch-{key}{q[key]}{suffix}"
                break
    if name is None and q.get("q"):
        name = f"search-{slug(q['q'])}{suffix}"
    if name is None:
        name = "rss" if t in ("tvsearch", "movie", "music") else "empty"
    offset = q.get("offset", "0")
    if offset not in ("", "0"):
        name += f"-offset{offset}"
    return name + ".xml"


def synth_nzb(guid: str) -> bytes:
    return (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd">\n'
        '<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">\n'
        f'<file poster="fixture@fixture.invalid" date="1736478720" subject="{guid} (1/1)">\n'
        "<groups><group>alt.binaries.fixture</group></groups>\n"
        f'<segments><segment bytes="768000" number="1">{guid}-1@fixture.invalid</segment></segments>\n'
        "</file>\n</nzb>\n"
    ).encode()


def bencode(v) -> bytes:
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, bytes):
        return b"%d:" % len(v) + v
    if isinstance(v, str):
        return bencode(v.encode())
    if isinstance(v, list):
        return b"l" + b"".join(bencode(x) for x in v) + b"e"
    if isinstance(v, dict):
        return b"d" + b"".join(bencode(k) + bencode(v[k]) for k in sorted(v)) + b"e"
    raise TypeError(type(v))


def synth_torrent(guid: str) -> bytes:
    # A single-file torrent whose info hash is stable per guid.
    pieces = hashlib.sha1(guid.encode()).digest()
    return bencode(
        {
            "announce": "udp://tracker.invalid:6969/announce",
            "info": {"length": 768000, "name": f"{guid}.mkv", "piece length": 1048576, "pieces": pieces, "private": 1},
        }
    )

MOCK_USER = "mock"
MOCK_PASSWORD = "mock"
QBIT_SESSION = "mock-session-cookie"
TRANSMISSION_SESSION = "mock-transmission-session-id"
ITEM_SIZE = 768000


def bdecode(data: bytes, i: int = 0):
    """Decode one bencoded value at `i`; dictionaries record where their
    `info` value starts and ends under `__info__` so its hash can be taken."""
    c = data[i : i + 1]
    if c == b"i":
        j = data.index(b"e", i)
        return int(data[i + 1 : j]), j + 1
    if c == b"l":
        i += 1
        out = []
        while data[i : i + 1] != b"e":
            v, i = bdecode(data, i)
            out.append(v)
        return out, i + 1
    if c == b"d":
        i += 1
        out = {}
        while data[i : i + 1] != b"e":
            k, i = bdecode(data, i)
            start = i
            v, i = bdecode(data, i)
            out[k] = v
            if k == b"info":
                out[b"__info__"] = (start, i)
        return out, i + 1
    j = data.index(b":", i)
    n = int(data[i:j])
    return data[j + 1 : j + 1 + n], j + 1 + n


def torrent_summary(data: bytes) -> tuple[str, str, int]:
    """(info hash upper-case hex, name, total size) of a .torrent file."""
    meta, _ = bdecode(data)
    start, end = meta[b"__info__"]
    info = meta[b"info"]
    size = info.get(b"length") or sum(f.get(b"length", 0) for f in info.get(b"files", []))
    return hashlib.sha1(data[start:end]).hexdigest().upper(), info[b"name"].decode(), int(size)


def magnet_summary(url: str) -> tuple[str, str]:
    """(info hash, display name) of a magnet link; the hash is required."""
    q = urllib.parse.parse_qs(url.partition("?")[2])
    xt = next((x for x in q.get("xt", []) if x.startswith("urn:btih:")), "")
    hash_ = xt.rpartition(":")[2].upper()
    if len(hash_) != 40:
        raise ValueError("magnet without a 40 character btih")
    return hash_, (q.get("dn") or [hash_])[0]


def parse_multipart(body: bytes, content_type: str) -> dict[str, tuple[str | None, bytes]]:
    """Form parts by name: (filename, data)."""
    boundary = content_type.split("boundary=", 1)[1].split(";")[0].strip().strip('"').encode()
    out = {}
    for part in body.split(b"--" + boundary)[1:]:
        if part.startswith(b"--"):
            break
        head, _, data = part.lstrip(b"\r\n").partition(b"\r\n\r\n")
        if data.endswith(b"\r\n"):
            data = data[:-2]
        name, filename = None, None
        for line in head.decode("latin-1").split("\r\n"):
            if line.lower().startswith("content-disposition:"):
                for piece in line.split(";")[1:]:
                    k, _, v = piece.strip().partition("=")
                    v = v.strip('"')
                    if k == "name":
                        name = v
                    elif k == "filename":
                        filename = v
        if name is not None:
            out[name] = (filename, data)
    return out


class ClientState:
    """What the four mock download clients remember between requests."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.reset()

    def reset(self) -> None:
        self.sab: list[dict] = []
        self.nzbget: list[dict] = []
        self.qbit: list[dict] = []
        self.qbit_categories: dict[str, str] = {"tv": "", "movies": dl("/movies"), "music": dl("/music")}
        self.notifications: list[dict] = []
        self.transmission: list[dict] = []
        self.seq = 0
        self.exchanges: list[dict] = []
        self.lidarr: dict[int, dict] = {}
        self.feeds: dict[str, bytes] = {}

    def next_seq(self) -> int:
        self.seq += 1
        return self.seq

    # Each client keeps dicts with `id`, `title`, `category`, `size`, `done`
    # (bytes), `state` in {"downloading", "completed", "failed"} plus what
    # its protocol needs. `complete`/`fail` move an item along.
    def items(self, client: str) -> list[dict]:
        return {"sabnzbd": self.sab, "nzbget": self.nzbget, "qbittorrent": self.qbit, "transmission": self.transmission}[client]

    def find(self, client: str, q: dict[str, str]) -> dict | None:
        """The item `id=` or `title=` of a control request names."""
        for item in self.items(client):
            if q.get("id") and item["id"].lower() == q["id"].lower():
                return item
            if q.get("title") and item["title"].lower() == q["title"].lower():
                return item
        return None

    def advance(self, client: str, id_: str, state: str, q: dict[str, str] | None = None) -> bool:
        q = dict(q or {})
        q.setdefault("id", id_)
        for item in self.items(client):
            if item is self.find(client, q):
                item["state"] = state
                item["done"] = item["size"] if state == "completed" else item["done"]
                if state == "completed":
                    materialise(complete_dir(client, item), item["title"], q or {})
                return True
        return False


STATE = ClientState()


def complete_dir(client: str, item: dict) -> str:
    """The folder a client reports for a finished item (no trailing slash)."""
    if client == "sabnzbd":
        return dl(f"/complete/{item['category']}/{item['title']}")
    if client == "nzbget":
        return dl(f"/completed/{item['category']}/{item['title']}")
    if client == "qbittorrent":
        return qbit_save_path(item) + item["title"]
    return f"{item['dir'].rstrip('/')}/{item['title']}"


def inside_mock_dirs(path: str) -> bool:
    """Only the mock's own directories are written to or deleted from."""
    if not path.startswith("/") or "/../" in path + "/":
        return False
    return any(path == d or path.startswith(d + "/") for d in (DOWNLOADS, TV, MOVIES, MUSIC))


def remove_path(path: str) -> bool:
    """Delete a file or a folder tree the mock put on disk."""
    target = Path(path)
    if target.is_dir():
        shutil.rmtree(target)
        log(f"removed folder {path}")
        return True
    if target.is_file():
        target.unlink()
        log(f"removed {path}")
        return True
    return False


def delete_data(client: str, item: dict) -> None:
    """What a real client does when asked to delete an item's data."""
    folder = complete_dir(client, item)
    if inside_mock_dirs(folder):
        remove_path(folder)


def qbit_save_path(t: dict) -> str:
    return dl(f"/{t['category']}/") if t["category"] else dl("/")


def music_clips(spec: str) -> list[Path]:
    """The audio clips `music=` names: folders whole, or single files, all
    under tests/fixtures/music and nowhere else."""
    clips: list[Path] = []
    for item in filter(None, spec.split(",")):
        if item.startswith("/") or ".." in item.split("/"):
            log(f"music clip {item} refused")
            continue
        source = MUSIC_CLIPS / item
        clips.extend(sorted(p for p in source.iterdir() if p.is_file()) if source.is_dir() else [source])
    return clips


def materialise(folder: str, title: str, q: dict[str, str]) -> None:
    """Copy the fixture clips into `folder` as the download's files."""
    target = Path(folder)
    target.mkdir(parents=True, exist_ok=True)
    if q.get("music"):
        for source in music_clips(q["music"]):
            if not source.is_file():
                log(f"no clip {source}; not written")
                continue
            dest = target / source.name
            dest.write_bytes(source.read_bytes())
            log(f"wrote {dest} ({dest.stat().st_size} bytes)")
        return
    files = [(q.get("clip") or "episode", f"{title}.mkv")]
    for extra in filter(None, (q.get("extras") or "").split(",")):
        clip, _, name = extra.partition(":")
        files.append((clip, (name or f"{title}.{clip}.mkv").replace("{title}", title)))
    for clip, name in files:
        source = MEDIA / f"{clip}.mkv"
        if not source.is_file():
            log(f"no clip {source}; the folder {folder} stays empty")
            continue
        dest = target / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(source.read_bytes())
        log(f"wrote {dest} ({dest.stat().st_size} bytes)")


def basic_auth_ok(headers) -> bool:
    auth = headers.get("Authorization", "")
    if not auth.startswith("Basic "):
        return False
    try:
        user, _, password = base64.b64decode(auth[6:]).decode().partition(":")
    except Exception:
        return False
    return user == MOCK_USER and password == MOCK_PASSWORD


def hms(seconds: int) -> str:
    return f"{seconds // 3600}:{seconds % 3600 // 60:02d}:{seconds % 60:02d}"


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # The headers and the body are two writes: without this, each answer on
    # a kept-alive connection waits 40 ms for the client's delayed ACK.
    disable_nagle_algorithm = True
    fixtures: Path
    logfile: Path | None
    tls: ssl.SSLContext | None = None
    record_metadata = False
    # The host a CONNECT tunnel was opened to; its requests carry only a path.
    tunnel: str | None = None

    def do_CONNECT(self):
        host, _, _port = self.path.rpartition(":")
        if (host not in METADATA_HOSTS and host not in INDEXER_HOSTS and host not in tracker_hosts()) or Handler.tls is None:
            self.close_connection = True
            return self.reply(403, b"", "text/plain", f"connect {host} refused")
        self.send_response(200, "Connection established")
        self.end_headers()
        self.record(200, f"connect {host}")
        try:
            conn = Handler.tls.wrap_socket(self.connection, server_side=True)
        except (ssl.SSLError, OSError) as e:
            log(f"TLS with the client failed for {host}: {e}")
            self.close_connection = True
            return
        self.connection = conn
        self.rfile = conn.makefile("rb", self.rbufsize)
        self.wfile = socketserver._SocketWriter(conn)
        self.tunnel = host

    def log_message(self, fmt, *args):
        pass

    def record(self, status: int, served: str) -> None:
        parsed = urllib.parse.urlparse(self.path)
        entry = {
            "time": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "method": self.command,
            "path": parsed.path,
            "query": dict(urllib.parse.parse_qsl(parsed.query, keep_blank_values=True)),
            "userAgent": self.headers.get("User-Agent", ""),
            "status": status,
            "served": served,
        }
        if self.logfile:
            with self.logfile.open("a", encoding="utf-8") as f:
                f.write(json.dumps(entry, ensure_ascii=False) + "\n")
        log(f"{status} {self.command} {parsed.path}?{parsed.query} -> {served}")

    def reply(self, status: int, body: bytes, content_type: str, served: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        self.record(status, served)

    def do_GET(self):
        self.dispatch(b"")

    do_HEAD = do_GET

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        self.dispatch(self.rfile.read(length))

    do_PUT = do_POST
    do_DELETE = do_POST

    def dispatch(self, body: bytes) -> None:
        # Inside a tunnel, or a plain proxy request with an absolute URI: the
        # host becomes the first path segment, as Unarr's tests ask for it.
        if self.tunnel:
            self.path = f"/{self.tunnel}{self.path}"
        elif self.path.startswith("http://"):
            absolute = urllib.parse.urlsplit(self.path)
            target = (absolute.path or "/") + (f"?{absolute.query}" if absolute.query else "")
            if absolute.hostname in FORWARDS:
                return self.forward(absolute.hostname, target, body)
            if absolute.hostname in LIDARR_HOSTS:
                return self.lidarr(absolute.hostname, target, body)
            # A plain proxy request for any other host is refused at once,
            # as its CONNECT would be: nothing leaves the machine.
            if absolute.hostname not in METADATA_HOSTS and absolute.hostname not in INDEXER_HOSTS and absolute.hostname not in tracker_hosts() and not absolute.hostname.endswith(FEEDS):
                self.close_connection = True
                return self.reply(403, b"", "text/plain", f"proxy {absolute.hostname} refused")
            self.path = f"/{absolute.hostname}{absolute.path or '/'}" + (f"?{absolute.query}" if absolute.query else "")
        parsed = urllib.parse.urlparse(self.path)
        q = dict(urllib.parse.parse_qsl(parsed.query, keep_blank_values=True))
        path = parsed.path
        host, _, rest = path[1:].partition("/")
        if host.endswith(FEEDS):
            return self.feed(host.removesuffix(FEEDS), rest, q)
        if host == "api.acoustid.org":
            return self.acoustid(body)
        if host in METADATA_HOSTS:
            return self.metadata(host, "/" + rest, parsed.query, body if self.command == "POST" else None)
        if host in tracker_hosts():
            return self.tracker(host, "/" + rest, parsed.query, body)
        if host in INDEXER_HOSTS:
            kind = INDEXER_HOSTS[host]
            if q.get("t") == "movie":
                kind = f"movies/{kind}"
            if q.get("t") == "search" and not q.get("q"):
                # Prowlarr's RSS and its test ask `t=search` with no query.
                q = {**q, "t": "tvsearch"}
            return self.indexer(kind, q, any_key=True, host=host)
        # The indexers Radarr is pointed at live under /movies, with their
        # own caps and feeds, so Sonarr's answers never change with them.
        for kind in ("newznab", "torznab", "movies/newznab", "movies/torznab", "movies/empty", "music/newznab", "music/torznab", "music/empty"):
            prefix = f"/{kind}"
            if path == f"{prefix}/api":
                return self.indexer(kind, q)
            if path.startswith(f"{prefix}/download/"):
                return self.download(kind, path.rsplit("/", 1)[-1])
        with STATE.lock:
            if path == "/sabnzbd/api":
                return self.sabnzbd(q, body)
            if path == "/nzbget/jsonrpc":
                return self.nzbget(body)
            if path.startswith("/qbittorrent/api/v2/"):
                return self.qbittorrent(path[len("/qbittorrent/api/v2/"):], q, body)
            if path == "/transmission/rpc":
                return self.transmission(body)
            if path.startswith("/mock/"):
                return self.control(path[len("/mock/"):], q, body)
            if path == "/identity" or path.startswith("/library/"):
                return self.plex(path, q, body)
            if path.startswith("/discord/"):
                return self.discord(q, body)
            if path == "/webhook" or path.startswith("/webhook/"):
                return self.webhook(q, body)
        self.reply(404, b"not found\n", "text/plain", "404")

    def json(self, obj, served: str, status: int = 200, headers: dict | None = None) -> None:
        body = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        self.record(status, served)

    def text(self, status: int, text: str, served: str, headers: dict | None = None) -> None:
        body = text.encode()
        self.send_response(status)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        self.record(status, served)

    def form(self, body: bytes) -> dict[str, str]:
        """A posted form, urlencoded or multipart (file parts as bytes)."""
        ctype = self.headers.get("Content-Type", "")
        if ctype.startswith("multipart/form-data"):
            return {k: (v[1] if v[0] is not None else v[1].decode()) for k, v in parse_multipart(body, ctype).items()}
        return {k: v for k, v in urllib.parse.parse_qsl(body.decode(), keep_blank_values=True)}

    # --- control

    def control(self, rest: str, q: dict[str, str], body: bytes = b"") -> None:
        if rest == "reset":
            STATE.reset()
            return self.json({"ok": True}, "mock/reset")
        if rest == "feeds":
            STATE.feeds[q.get("name", "")] = body
            return self.json({"ok": True}, "mock/feeds")
        if rest == "notifications":
            return self.json(list(STATE.notifications), "mock/notifications")
        if rest == "exchanges":
            return self.json(list(STATE.exchanges), "mock/exchanges")
        if rest == "exchanges/clear":
            STATE.exchanges.clear()
            return self.json({"ok": True}, "mock/exchanges/clear")
        if rest == "lidarr":
            return self.json(sorted(STATE.lidarr.values(), key=lambda i: i["id"]), "mock/lidarr")
        if rest.startswith("app/"):
            # `GET /mock/app/<host>/<path>`: what a forwarded application
            # holds, asked with the fixtures' API key; another method is
            # passed on with its JSON body (a command posted to the real
            # Lidarr while Prowlarr records, milestone 6d).
            import http.client
            host, _, tail = rest[len("app/"):].partition("/")
            if host not in FORWARDS:
                return self.json({"error": f"{host} is not forwarded"}, "mock/app", 404)
            addr, port = FORWARDS[host]
            query = urllib.parse.urlparse(self.path).query
            if query:
                tail = f"{tail}?{query}"
            conn = http.client.HTTPConnection(addr, port, timeout=60)
            headers = {"X-Api-Key": API_KEY, "Accept": "application/json"}
            if body:
                headers["Content-Type"] = "application/json"
            conn.request(self.command, "/" + tail, body=body or None, headers=headers)
            response = conn.getresponse()
            answer = json.loads(response.read() or b"null")
            conn.close()
            return self.json(answer, f"mock/app/{host}", response.status)
        if rest == "notifications/clear":
            STATE.notifications.clear()
            return self.json({"ok": True}, "mock/notifications/clear")
        if rest == "plex/sections":
            # Where Plex says its movie library is, when it sees the files
            # under another path than the application does.
            global PLEX_MOVIES
            PLEX_MOVIES = (q.get("movies") or "").rstrip("/") or None
            return self.json({"ok": True, "movies": PLEX_MOVIES or MOVIES}, "mock/plex/sections")
        client, _, action = rest.partition("/")
        if client in ("sabnzbd", "nzbget", "qbittorrent", "transmission") and action in ("complete", "fail"):
            found = STATE.advance(client, q.get("id", ""), "completed" if action == "complete" else "failed", q)
            return self.json({"ok": found}, f"mock/{client}/{action}", 200 if found else 404)
        if rest in ("fs/write", "fs/remove"):
            path = q.get("path", "")
            if not inside_mock_dirs(path):
                return self.json({"ok": False, "error": f"{path} is not under {DOWNLOADS}, {TV}, {MOVIES} or {MUSIC}"}, f"mock/{rest}", 400)
            if rest == "fs/write":
                source = (music_clips(q["music"]) or [MUSIC_CLIPS / q["music"]])[0] if q.get("music") else MEDIA / f"{q.get('clip') or 'episode'}.mkv"
                if not source.is_file():
                    return self.json({"ok": False, "error": f"no clip {source}"}, "mock/fs/write", 404)
                Path(path).parent.mkdir(parents=True, exist_ok=True)
                Path(path).write_bytes(source.read_bytes())
                log(f"wrote {path}")
                return self.json({"ok": True, "size": Path(path).stat().st_size}, "mock/fs/write")
            removed = remove_path(path)
            return self.json({"ok": removed}, "mock/fs/remove", 200 if removed else 404)
        self.reply(404, b"not found\n", "text/plain", "404")

    # --- The applications Prowlarr syncs

    def exchange(self, host: str, target: str, body: bytes, status: int, answer: bytes) -> None:
        """Keep one exchange with an application, its bodies decoded."""
        def decoded(raw: bytes):
            if not raw:
                return None
            try:
                return json.loads(raw)
            except ValueError:
                return raw.decode(errors="replace")
        STATE.exchanges.append({"app": host, "method": self.command, "path": target,
                                "body": decoded(body), "status": status, "response": decoded(answer)})

    def forward(self, host: str, target: str, body: bytes) -> None:
        """A plain proxy request passed on to a running application."""
        import http.client
        addr, port = FORWARDS[host]
        keep = {"accept", "content-type", "x-api-key", "authorization", "user-agent", "x-prowlarr-client"}
        headers = {k: v for k, v in self.headers.items() if k.lower() in keep}
        conn = http.client.HTTPConnection(addr, port, timeout=600)
        try:
            conn.request(self.command, target, body=body if body or self.command in ("POST", "PUT") else None, headers=headers)
            response = conn.getresponse()
            answer = response.read()
            status = response.status
            relayed = [(k, v) for k, v in response.getheaders()
                       if k.lower() in ("content-type", "x-application-version", "location", "retry-after")]
        except OSError as e:
            self.close_connection = True
            return self.reply(502, str(e).encode(), "text/plain", f"forward {host} failed")
        finally:
            conn.close()
        if host not in QUIET_FORWARDS:
            with STATE.lock:
                self.exchange(host, target, body, status, answer)
        self.send_response(status)
        for k, v in relayed:
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(answer)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(answer)
        self.record(status, f"forward {host}")

    def lidarr(self, host: str, target: str, body: bytes) -> None:
        """Lidarr's indexer API as `LidarrV1Proxy` uses it."""
        path = urllib.parse.urlsplit(target).path.rstrip("/")
        headers = {"X-Application-Version": LIDARR_VERSION}
        if self.headers.get("X-Api-Key") != API_KEY:
            return self.answer_lidarr(host, target, body, 401, {"message": "Unauthorized"}, headers)
        try:
            sent = json.loads(body) if body else None
        except ValueError:
            sent = None
        with STATE.lock:
            items = STATE.lidarr
            m = re.fullmatch(r"/api/v1/indexer/(\d+)", path)
            if path == "/api/v1/system/status":
                return self.answer_lidarr(host, target, body, 200, {"appName": "Lidarr", "version": LIDARR_VERSION}, headers)
            if path == "/api/v1/indexer/schema" and self.command == "GET":
                schema = json.loads((Handler.fixtures / "prowlarr" / "sync" / "lidarr-indexer-schema.json").read_text(encoding="utf-8"))
                return self.answer_lidarr(host, target, body, 200, schema, headers)
            if path == "/api/v1/indexer/test" and self.command == "POST":
                return self.answer_lidarr(host, target, body, 200, {}, headers)
            if path == "/api/v1/indexer" and self.command == "GET":
                return self.answer_lidarr(host, target, body, 200, sorted(items.values(), key=lambda i: i["id"]), headers)
            if path == "/api/v1/indexer" and self.command == "POST" and isinstance(sent, dict):
                item = dict(sent, id=max(items, default=0) + 1)
                items[item["id"]] = item
                return self.answer_lidarr(host, target, body, 201, item, headers)
            if m and int(m.group(1)) not in items:
                return self.answer_lidarr(host, target, body, 404, {"message": "NotFound", "description": None}, headers)
            if m and self.command == "GET":
                return self.answer_lidarr(host, target, body, 200, items[int(m.group(1))], headers)
            if m and self.command == "PUT" and isinstance(sent, dict):
                item = dict(sent, id=int(m.group(1)))
                items[item["id"]] = item
                return self.answer_lidarr(host, target, body, 202, item, headers)
            if m and self.command == "DELETE":
                del items[int(m.group(1))]
                return self.answer_lidarr(host, target, body, 200, {}, headers)
        self.answer_lidarr(host, target, body, 404, {"message": "NotFound", "description": None}, headers)

    def answer_lidarr(self, host: str, target: str, body: bytes, status: int, obj, headers: dict) -> None:
        self.exchange(host, target, body, status, json.dumps(obj).encode())
        self.json(obj, f"lidarr {status}", status, headers)

    # --- Notification targets: Plex Media Server, Discord, a generic webhook

    def notified(self, service: str, q: dict[str, str], body: bytes) -> dict:
        """Keep what a notification target received, for the goldens."""
        parsed = urllib.parse.urlparse(self.path)
        keep = ("content-type", "authorization")
        headers = {k.lower(): v for k, v in self.headers.items() if k.lower() in keep or k.lower().startswith("x-")}
        try:
            decoded = json.loads(body) if body else None
        except ValueError:
            decoded = body.decode(errors="replace")
        entry = {"service": service, "method": self.command, "path": parsed.path, "query": q, "headers": headers, "body": decoded}
        STATE.notifications.append(entry)
        return entry

    def plex(self, path: str, q: dict[str, str], body: bytes) -> None:
        self.notified("plex", q, body)
        if q.get("X-Plex-Token") != PLEX_TOKEN:
            return self.json({"errors": [{"code": 1001, "message": "Unauthorized", "status": 401}]}, "plex/401", 401)
        if path == "/identity":
            return self.json({"MediaContainer": {"size": 0, "claimed": True, "machineIdentifier": "6d0f2a9c1b3e4d5f8a7b6c5d4e3f2a1b0c9d8e7f", "version": PLEX_VERSION}}, "plex/identity")
        if path == "/library/sections":
            return self.json({"MediaContainer": {"size": 3, "allowSync": False, "title1": "Plex Library", "Directory": [
                {"allowSync": True, "art": "/:/resources/show-fanart.jpg", "composite": "/library/sections/2/composite/1736478720", "filters": True, "refreshing": False, "thumb": "/:/resources/show.png", "key": "2", "type": "show", "title": "TV Shows", "agent": "tv.plex.agents.series", "scanner": "Plex TV Series", "language": "en-US", "uuid": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0", "updatedAt": 1736478720, "createdAt": 1736478720, "scannedAt": 1736478720, "content": True, "directory": True, "contentChangedAt": 1, "hidden": 0, "Location": [{"id": 2, "path": TV}]},
                {"allowSync": True, "art": "/:/resources/movie-fanart.jpg", "composite": "/library/sections/1/composite/1736478720", "filters": True, "refreshing": False, "thumb": "/:/resources/movie.png", "key": "1", "type": "movie", "title": "Movies", "agent": "tv.plex.agents.movie", "scanner": "Plex Movie", "language": "en-US", "uuid": "1a2b3c4d-5e6f-7081-92a3-b4c5d6e7f809", "updatedAt": 1736478720, "createdAt": 1736478720, "scannedAt": 1736478720, "content": True, "directory": True, "contentChangedAt": 1, "hidden": 0, "Location": [{"id": 1, "path": PLEX_MOVIES or MOVIES}]},
                {"allowSync": True, "art": "/:/resources/artist-fanart.jpg", "composite": "/library/sections/3/composite/1736478720", "filters": True, "refreshing": False, "thumb": "/:/resources/artist.png", "key": "3", "type": "artist", "title": "Music", "agent": "tv.plex.agents.music", "scanner": "Plex Music", "language": "en-US", "uuid": "2b3c4d5e-6f70-8192-a3b4-c5d6e7f8091a", "updatedAt": 1736478720, "createdAt": 1736478720, "scannedAt": 1736478720, "content": True, "directory": True, "contentChangedAt": 1, "hidden": 0, "Location": [{"id": 3, "path": MUSIC}]},
            ]}}, "plex/sections")
        m = re.fullmatch(r"/library/sections/(\d+)/refresh", path)
        if m:
            return self.reply(200, b"", "text/html", f"plex/refresh-{m.group(1)}")
        self.json({"errors": [{"code": 1002, "message": "Not Found", "status": 404}]}, "plex/404", 404)

    def discord(self, q: dict[str, str], body: bytes) -> None:
        self.notified("discord", q, body)
        if self.command != "POST":
            return self.json({"message": "405: Method Not Allowed", "code": 0}, "discord/405", 405)
        self.reply(204, b"", "text/plain", "discord/webhook")

    def webhook(self, q: dict[str, str], body: bytes) -> None:
        self.notified("webhook", q, body)
        self.json({"ok": True}, "webhook")

    # --- SABnzbd

    def sabnzbd(self, q: dict[str, str], body: bytes) -> None:
        mode = q.get("mode", "")
        if "apikey" in q:
            if q["apikey"] != API_KEY:
                return self.json({"status": False, "error": "API Key Incorrect"}, "sabnzbd/key-incorrect")
        elif q.get("ma_username") != MOCK_USER or q.get("ma_password") != MOCK_PASSWORD:
            return self.json({"status": False, "error": "API Key Required"}, "sabnzbd/key-required")
        if mode == "version":
            return self.json({"version": "4.4.1"}, "sabnzbd/version")
        if mode == "get_config":
            return self.json(
                {
                    "config": {
                        "misc": {
                            "complete_dir": dl("/complete"),
                            "tv_categories": ["sorted"],
                            "enable_tv_sorting": True,
                            "movie_categories": [],
                            "enable_movie_sorting": False,
                            "date_categories": [],
                            "enable_date_sorting": False,
                            "pre_check": False,
                            "history_retention": "",
                            "history_retention_option": "all",
                            "history_retention_number": 0,
                        },
                        "categories": [
                            {"name": "*", "dir": "", "priority": 0, "pp": "3", "script": "None", "newzbin": ""},
                            {"name": "tv", "dir": "tv", "priority": -100, "pp": "", "script": "Default", "newzbin": ""},
                            {"name": "movies", "dir": "movies", "priority": -100, "pp": "", "script": "Default", "newzbin": ""},
                            {"name": "nojob", "dir": "nojob*", "priority": -100, "pp": "", "script": "Default", "newzbin": ""},
                            {"name": "sorted", "dir": "sorted", "priority": -100, "pp": "", "script": "Default", "newzbin": ""},
                        ],
                        "servers": [],
                        "sorters": [],
                    }
                },
                "sabnzbd/get_config",
            )
        if mode == "fullstatus":
            return self.json({"status": {"completedir": dl("/complete")}}, "sabnzbd/fullstatus")
        if mode == "addurl":
            # By link (Prowlarr's redirect grabs): SABnzbd fetches it and
            # names the item after the file.
            link = q.get("name", "")
            if not link.startswith(("http://", "https://")):
                return self.json({"status": False, "error": "no url"}, "sabnzbd/addurl-empty")
            file = re.split(r"[?#]", link)[0].rsplit("/", 1)[-1]
            item = {
                "id": f"SABnzbd_nzo_mock{STATE.next_seq()}",
                "title": file[:-4] if file.lower().endswith(".nzb") else file,
                "category": q.get("cat") or "*",
                "priority": int(q.get("priority", "-100")),
                "size": ITEM_SIZE,
                "done": 0,
                "state": "downloading",
            }
            STATE.sab.append(item)
            return self.json({"status": True, "nzo_ids": [item["id"]]}, "sabnzbd/addurl")
        if mode == "addfile":
            parts = parse_multipart(body, self.headers.get("Content-Type", ""))
            filename, data = parts.get("name", (None, b""))
            if not filename or not data:
                return self.json({"status": False, "error": "no nzb uploaded"}, "sabnzbd/addfile-empty")
            item = {
                "id": f"SABnzbd_nzo_mock{STATE.next_seq()}",
                "title": filename[:-4] if filename.lower().endswith(".nzb") else filename,
                "category": q.get("cat", "*"),
                "priority": int(q.get("priority", "-100")),
                "size": ITEM_SIZE,
                "done": 0,
                "state": "downloading",
            }
            STATE.sab.append(item)
            return self.json({"status": True, "nzo_ids": [item["id"]]}, "sabnzbd/addfile")
        if mode == "queue":
            if q.get("name") == "delete":
                ids = q.get("value", "").split(",")
                STATE.sab = [i for i in STATE.sab if not (i["id"] in ids and i["state"] == "downloading")]
                return self.json({"status": True, "nzo_ids": ids}, "sabnzbd/queue-delete")
            slots = []
            for n, i in enumerate(x for x in STATE.sab if x["state"] == "downloading"):
                if q.get("category") and i["category"] != q["category"]:
                    continue
                slots.append(
                    {
                        "status": "Downloading",
                        "index": n,
                        "timeleft": hms(600),
                        "mb": f"{i['size'] / 1048576:.2f}",
                        "filename": i["title"],
                        "priority": {-100: "Default", -2: "Paused", -1: "Low", 0: "Normal", 1: "High", 2: "Force"}[i["priority"]],
                        "cat": i["category"],
                        "mbleft": f"{(i['size'] - i['done']) / 1048576:.2f}",
                        "percentage": str(i["done"] * 100 // i["size"]),
                        "nzo_id": i["id"],
                    }
                )
            return self.json({"queue": {"my_home": dl(), "paused": False, "slots": slots}}, "sabnzbd/queue")
        if mode == "history":
            if q.get("name") == "delete":
                ids = q.get("value", "").split(",")
                if q.get("del_files") == "1":
                    for i in STATE.sab:
                        if i["id"] in ids and i["state"] != "downloading":
                            delete_data("sabnzbd", i)
                STATE.sab = [i for i in STATE.sab if not (i["id"] in ids and i["state"] != "downloading")]
                return self.json({"status": True, "nzo_ids": ids}, "sabnzbd/history-delete")
            slots = []
            for i in STATE.sab:
                if i["state"] == "downloading" or (q.get("category") and i["category"] != q["category"]):
                    continue
                failed = i["state"] == "failed"
                slots.append(
                    {
                        "fail_message": "Unpacking failed, archive requires a password" if failed else "",
                        "bytes": i["size"],
                        "category": i["category"],
                        "nzb_name": i["title"] + ".nzb",
                        "download_time": 60,
                        "storage": "" if failed else complete_dir("sabnzbd", i),
                        "status": "Failed" if failed else "Completed",
                        "nzo_id": i["id"],
                        "name": i["title"],
                    }
                )
            return self.json({"history": {"paused": False, "slots": slots}}, "sabnzbd/history")
        return self.json({"status": False, "error": f"not supported by the mock: {mode}"}, f"sabnzbd/{mode}")

    # --- NZBGet

    def nzbget(self, body: bytes) -> None:
        if not basic_auth_ok(self.headers):
            return self.text(401, "Unauthorized", "nzbget/401", {"WWW-Authenticate": 'Basic realm="NZBGet"'})
        try:
            call = json.loads(body or b"{}")
        except ValueError:
            return self.json({"version": "1.1", "error": {"name": "JSONRPCError", "code": 1, "message": "bad json"}, "result": None}, "nzbget/bad-json")
        method = call.get("method", "")
        params = call.get("params", [])
        rid = call.get("id")

        def ok(result, served):
            return self.json({"version": "1.1", "result": result, "error": None, "id": rid}, f"nzbget/{served}")

        def lohi(n):
            return n & 0xFFFFFFFF, n >> 32

        if method == "version":
            return ok("24.3", "version")
        if method == "config":
            cfg = [
                ("MainDir", dl()), ("DestDir", "${MainDir}/completed"), ("InterDir", "${MainDir}/intermediate"),
                ("AppendCategoryDir", "yes"), ("KeepHistory", "7"),
                ("Category1.Name", "tv"), ("Category1.DestDir", ""), ("Category1.Unpack", "yes"), ("Category1.DefScript", ""), ("Category1.Aliases", ""),
                ("Category2.Name", "movies"), ("Category2.DestDir", dl("/movies")), ("Category2.Unpack", "yes"), ("Category2.DefScript", ""), ("Category2.Aliases", ""),
                ("Category3.Name", "music"), ("Category3.DestDir", dl("/music")), ("Category3.Unpack", "yes"), ("Category3.DefScript", ""), ("Category3.Aliases", ""),
            ]
            return ok([{"Name": k, "Value": v} for k, v in cfg], "config")
        if method == "status":
            remaining = sum(i["size"] - i["done"] for i in STATE.nzbget if i["state"] == "downloading")
            lo, hi = lohi(remaining)
            return ok({"RemainingSizeLo": lo, "RemainingSizeHi": hi, "DownloadedSizeLo": 0, "DownloadedSizeHi": 0, "DownloadRate": 1048576, "AverageDownloadRate": 1048576, "DownloadLimit": 0, "DownloadPaused": False}, "status")
        if method == "listgroups":
            groups = []
            for i in STATE.nzbget:
                if i["state"] != "downloading":
                    continue
                size_lo, size_hi = lohi(i["size"])
                rem_lo, rem_hi = lohi(i["size"] - i["done"])
                groups.append({"NZBID": i["nzb_id"], "FirstID": i["nzb_id"], "LastID": i["nzb_id"], "NZBName": i["title"], "Category": i["category"], "FileSizeLo": size_lo, "FileSizeHi": size_hi, "RemainingSizeLo": rem_lo, "RemainingSizeHi": rem_hi, "PausedSizeLo": 0, "PausedSizeHi": 0, "MinPriority": i["priority"], "MaxPriority": i["priority"], "ActiveDownloads": 1, "Parameters": [{"Name": "drone", "Value": i["id"]}]})
            return ok(groups, "listgroups")
        if method == "history":
            hist = []
            for i in reversed(STATE.nzbget):
                if i["state"] == "downloading":
                    continue
                size_lo, size_hi = lohi(i["size"])
                failed = i["state"] == "failed"
                hist.append({"ID": i["nzb_id"], "Name": i["title"], "Category": i["category"], "FileSizeLo": size_lo, "FileSizeHi": size_hi, "ParStatus": "FAILURE" if failed else "SUCCESS", "UnpackStatus": "NONE" if failed else "SUCCESS", "MoveStatus": "NONE" if failed else "SUCCESS", "ScriptStatus": "NONE", "DeleteStatus": "NONE", "MarkStatus": "NONE", "DestDir": complete_dir("nzbget", i), "FinalDir": "", "Parameters": [{"Name": "drone", "Value": i["id"]}]})
            return ok(hist, "history")
        if method == "append":
            # append(NZBFilename, Content, Category, Priority, AddToTop, AddPaused, DupeKey, DupeScore, DupeMode, PPParameters)
            if len(params) < 10:
                return ok(0, "append-short")
            title, content, category, priority = params[0], params[1], params[2], params[3]
            if isinstance(content, str) and content.startswith(("http://", "https://")):
                # By link (Prowlarr's redirect grabs): NZBGet fetches it and
                # names the item after the file, with no title given.
                title = title or urllib.parse.urlsplit(content).path.rsplit("/", 1)[-1]
            else:
                try:
                    base64.b64decode(content, validate=True)
                except Exception:
                    return ok(0, "append-bad-content")
            pp = params[9] or []
            drone = pp[1] if len(pp) >= 2 and pp[0] == "drone" else None
            nzb_id = STATE.next_seq()
            STATE.nzbget.append({"id": drone or str(nzb_id), "nzb_id": nzb_id, "title": title[:-4] if title.lower().endswith(".nzb") else title, "category": category, "priority": priority, "size": ITEM_SIZE, "done": 0, "state": "downloading"})
            return ok(nzb_id, "append")
        if method == "editqueue":
            command, ids = params[0], params[3]
            ids = ids if isinstance(ids, list) else [ids]
            if command in ("GroupFinalDelete", "GroupDelete"):
                STATE.nzbget = [i for i in STATE.nzbget if not (i["nzb_id"] in ids and i["state"] == "downloading")]
            elif command in ("HistoryDelete", "HistoryFinalDelete"):
                if command == "HistoryFinalDelete":
                    for i in STATE.nzbget:
                        if i["nzb_id"] in ids and i["state"] != "downloading":
                            delete_data("nzbget", i)
                STATE.nzbget = [i for i in STATE.nzbget if not (i["nzb_id"] in ids and i["state"] != "downloading")]
            elif command == "HistoryRedownload":
                for i in STATE.nzbget:
                    if i["nzb_id"] in ids:
                        i["state"], i["done"] = "downloading", 0
            return ok(True, f"editqueue-{command}")
        return self.json({"version": "1.1", "result": None, "error": {"name": "JSONRPCError", "code": 1, "message": f"Method not found: {method}"}, "id": rid}, f"nzbget/{method}")

    # --- qBittorrent (Web API v2)

    def qbittorrent(self, rest: str, q: dict[str, str], body: bytes) -> None:
        if rest == "auth/login":
            f = self.form(body)
            if f.get("username") == MOCK_USER and f.get("password") == MOCK_PASSWORD:
                return self.text(200, "Ok.", "qbittorrent/login", {"Set-Cookie": f"SID={QBIT_SESSION}; HttpOnly; path=/"})
            return self.text(200, "Fails.", "qbittorrent/login-fails")
        auth = self.headers.get("Authorization", "")
        cookies = {c.strip().partition("=")[0]: c.strip().partition("=")[2] for c in self.headers.get("Cookie", "").split(";") if "=" in c}
        if auth != f"Bearer {API_KEY}" and cookies.get("SID") != QBIT_SESSION:
            return self.text(403, "Forbidden", "qbittorrent/403")
        f = self.form(body) if body else {}
        if rest == "app/webapiVersion":
            return self.text(200, "2.11.4", "qbittorrent/webapiVersion")
        if rest == "app/version":
            return self.text(200, "v5.1.2", "qbittorrent/version")
        if rest == "app/preferences":
            return self.json({"save_path": dl("/"), "max_ratio_enabled": False, "max_ratio": -1, "max_seeding_time_enabled": False, "max_seeding_time": -1, "max_inactive_seeding_time_enabled": False, "max_inactive_seeding_time": -1, "max_ratio_act": 0, "queueing_enabled": True, "dht": True}, "qbittorrent/preferences")
        if rest == "torrents/categories":
            return self.json({name: {"name": name, "savePath": path} for name, path in STATE.qbit_categories.items()}, "qbittorrent/categories")
        if rest == "torrents/createCategory":
            STATE.qbit_categories.setdefault(f.get("category", ""), f.get("savePath", ""))
            return self.text(200, "", "qbittorrent/createCategory")
        if rest == "torrents/info":
            out = []
            for t in STATE.qbit:
                if q.get("category") and t["category"] != q["category"]:
                    continue
                save_path = qbit_save_path(t)
                state = {"downloading": "downloading", "completed": "stoppedUP", "failed": "error"}[t["state"]]
                progress = t["done"] / t["size"]
                out.append({"hash": t["id"].lower(), "name": t["title"], "size": t["size"], "progress": progress, "eta": 8640000 if progress >= 1 else 600, "state": state, "category": t["category"], "save_path": save_path, "content_path": save_path + t["title"], "ratio": 0.0 if progress < 1 else 1.0, "ratio_limit": -2, "seeding_time_limit": -2, "inactive_seeding_time_limit": -2, "last_activity": 1736478720, "added_on": 1736478720})
            return self.json(out, "qbittorrent/info")
        if rest == "torrents/properties":
            for t in STATE.qbit:
                if t["id"].lower() == q.get("hash", "").lower():
                    return self.json({"hash": t["id"].lower(), "save_path": qbit_save_path(t), "seeding_time": 0}, "qbittorrent/properties")
            return self.text(404, "Not Found", "qbittorrent/properties-404")
        if rest == "torrents/files":
            for t in STATE.qbit:
                if t["id"].lower() == q.get("hash", "").lower():
                    return self.json([{"name": f"{t['title']}/{t['title']}.mkv", "size": t["size"], "progress": t["done"] / t["size"], "priority": 1}], "qbittorrent/files")
            return self.text(404, "Not Found", "qbittorrent/files-404")
        if rest == "torrents/add":
            try:
                if "urls" in f:
                    hash_, name = magnet_summary(f["urls"]) if f["urls"].startswith("magnet:") else (hashlib.sha1(f["urls"].encode()).hexdigest().upper(), f["urls"].rsplit("/", 1)[-1])
                    size = ITEM_SIZE
                else:
                    hash_, name, size = torrent_summary(f["torrents"])
            except Exception as e:
                log(f"qbittorrent add rejected: {e}")
                return self.text(200, "Fails.", "qbittorrent/add-fails")
            if any(t["id"] == hash_ for t in STATE.qbit):
                return self.text(200, "Ok.", "qbittorrent/add-duplicate")
            STATE.qbit.append({"id": hash_, "title": name[:-4] if name.endswith(".mkv") else name, "category": f.get("category", ""), "size": size or ITEM_SIZE, "done": 0, "state": "downloading", "paused": f.get("stopped", f.get("paused", "false")) == "true", "form": {k: v for k, v in f.items() if k != "torrents"}})
            return self.text(200, "Ok.", "qbittorrent/add")
        if rest == "torrents/delete":
            hashes = f.get("hashes", "").lower().split("|")
            if f.get("deleteFiles") == "true":
                for t in STATE.qbit:
                    if t["id"].lower() in hashes:
                        delete_data("qbittorrent", t)
            STATE.qbit = [t for t in STATE.qbit if t["id"].lower() not in hashes]
            return self.text(200, "", "qbittorrent/delete")
        if rest == "torrents/setCategory":
            for t in STATE.qbit:
                if t["id"].lower() in f.get("hashes", "").lower().split("|"):
                    t["category"] = f.get("category", "")
            return self.text(200, "", "qbittorrent/setCategory")
        if rest in ("torrents/setShareLimits", "torrents/topPrio", "torrents/setForceStart", "torrents/pause", "torrents/stop", "torrents/resume", "torrents/start"):
            return self.text(200, "", f"qbittorrent/{rest.split('/')[1]}")
        return self.text(404, "Not Found", f"qbittorrent/{rest}-404")

    # --- Transmission

    def transmission(self, body: bytes) -> None:
        if not basic_auth_ok(self.headers):
            return self.text(401, "401: Unauthorized", "transmission/401", {"WWW-Authenticate": 'Basic realm="Transmission"'})
        if self.headers.get("X-Transmission-Session-Id") != TRANSMISSION_SESSION:
            return self.text(409, "409: Conflict", "transmission/409", {"X-Transmission-Session-Id": TRANSMISSION_SESSION})
        try:
            call = json.loads(body or b"{}")
        except ValueError:
            return self.json({"result": "bad json", "arguments": {}}, "transmission/bad-json")
        method = call.get("method", "")
        args = call.get("arguments") or {}

        def ok(arguments, served):
            return self.json({"result": "success", "arguments": arguments}, f"transmission/{served}")

        def torrent_json(t):
            return {"id": t["tid"], "hashString": t["id"].lower(), "name": t["title"], "downloadDir": t["dir"], "totalSize": t["size"], "leftUntilDone": t["size"] - t["done"], "isFinished": t["state"] == "completed", "eta": -1 if t["state"] != "downloading" else 600, "status": {"downloading": 4, "completed": 6, "failed": 0}[t["state"]], "secondsDownloading": 60, "secondsSeeding": 0, "errorString": "Tracker gave an error: unregistered torrent" if t["state"] == "failed" else "", "downloadedEver": t["done"], "uploadedEver": 0, "seedRatioLimit": 2.0, "seedRatioMode": 0, "seedIdleLimit": 30, "seedIdleMode": 0, "file-count": 1, "labels": t["labels"]}

        def selected():
            ids = args.get("ids")
            if ids is None:
                return list(STATE.transmission)
            ids = [str(i).lower() for i in (ids if isinstance(ids, list) else [ids])]
            return [t for t in STATE.transmission if t["id"].lower() in ids or str(t["tid"]) in ids]

        if method == "session-get":
            return ok({"rpc-version": 17, "version": "4.0.6 (38c164933e)", "download-dir": dl(), "seedRatioLimit": 2.0, "seedRatioLimited": False, "idle-seeding-limit": 30, "idle-seeding-limit-enabled": False}, "session-get")
        if method == "torrent-get":
            return ok({"torrents": [torrent_json(t) for t in selected()]}, "torrent-get")
        if method == "torrent-add":
            try:
                if "metainfo" in args:
                    hash_, name, size = torrent_summary(base64.b64decode(args["metainfo"]))
                else:
                    filename = args.get("filename", "")
                    hash_, name = magnet_summary(filename) if filename.startswith("magnet:") else (hashlib.sha1(filename.encode()).hexdigest().upper(), filename.rsplit("/", 1)[-1])
                    size = ITEM_SIZE
            except Exception as e:
                return self.json({"result": f"invalid or corrupt torrent file: {e}", "arguments": {}}, "transmission/add-invalid")
            for t in STATE.transmission:
                if t["id"] == hash_:
                    return ok({"torrent-duplicate": {"id": t["tid"], "hashString": hash_.lower(), "name": t["title"]}}, "torrent-add-duplicate")
            tid = STATE.next_seq()
            t = {"id": hash_, "tid": tid, "title": name[:-4] if name.endswith(".mkv") else name, "category": "", "dir": args.get("download-dir") or dl(), "labels": args.get("labels") or [], "size": size or ITEM_SIZE, "done": 0, "state": "downloading", "paused": bool(args.get("paused"))}
            STATE.transmission.append(t)
            return ok({"torrent-added": {"id": tid, "hashString": hash_.lower(), "name": t["title"]}}, "torrent-add")
        if method == "torrent-set":
            for t in selected():
                if "labels" in args:
                    t["labels"] = list(args["labels"])
                for k in ("seedRatioLimit", "seedRatioMode", "seedIdleLimit", "seedIdleMode"):
                    if k in args:
                        t[k] = args[k]
            return ok({}, "torrent-set")
        if method == "torrent-remove":
            if args.get("delete-local-data"):
                for t in selected():
                    delete_data("transmission", t)
            gone = {t["id"] for t in selected()}
            STATE.transmission = [t for t in STATE.transmission if t["id"] not in gone]
            return ok({}, "torrent-remove")
        if method in ("queue-move-top", "torrent-start", "torrent-stop", "torrent-start-now"):
            return ok({}, method)
        return self.json({"result": f"method name not recognized: {method}", "arguments": {}}, f"transmission/{method}")

    # --- Metadata upstreams

    def acoustid(self, body: bytes) -> None:
        """AcoustID's lookup (Lidarr's FingerprintingService): a form, gzip
        compressed, of `fingerprint.<i>` and `duration.<i>`. Each
        fingerprint is answered from tests/fixtures/metadata/api.acoustid.org/
        fingerprints.json, hand-made in AcoustID's shape (decision 12 of
        docs/phase-6-lidarr.md: AcoustID knows no generated tone); an
        unknown one gets no result. The form is logged whole, so that a
        clip's fingerprint can be read from a recording."""
        if self.headers.get("Content-Encoding", "").lower() == "gzip":
            import gzip

            body = gzip.decompress(body)
        form = dict(urllib.parse.parse_qsl(body.decode("utf-8", "replace"), keep_blank_values=True))
        log(f"acoustid lookup: {json.dumps(form)}")
        if self.logfile:
            with self.logfile.open("a", encoding="utf-8") as f:
                f.write(json.dumps({"acoustidForm": form}, ensure_ascii=False) + "\n")
        stored = self.fixtures / "metadata" / "api.acoustid.org" / "fingerprints.json"
        known = json.loads(stored.read_text(encoding="utf-8")) if stored.exists() else {}
        answers = []
        i = 0
        while f"fingerprint.{i}" in form:
            if f"duration.{i}" not in form:
                return self.json(
                    {"error": {"code": 2, "message": f'missing required parameter "duration.{i}"'}, "status": "error"},
                    "acoustid error",
                )
            entry = known.get(form[f"fingerprint.{i}"])
            results = [] if entry is None else [entry]
            answers.append({"index": i, "results": results})
            i += 1
        return self.json({"fingerprints": answers, "status": "ok"}, f"acoustid {i} fingerprints")

    def metadata(self, host: str, path: str, query: str, body: bytes | None = None) -> None:
        if host in ARTWORK_HOSTS:
            name = artwork_file(path)
            image = self.fixtures / "metadata" / "artwork" / name
            content_type = "image/png" if name.endswith(".png") else "image/jpeg"
            return self.reply(200, image.read_bytes(), content_type, f"artwork/{name}")
        if host in SERVICES_HOSTS and path == "/v1/time":
            # The originals' system time check compares this with their own
            # clock; a recorded answer would be days off on the next run.
            now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f0Z")
            return self.json({"dateTimeUtc": now}, f"{host}/v1/time (now)")
        # The Servarr services are asked with the original's version, OS and
        # runtime in the query: one recording answers every version, so a
        # bump records from the new original with what the old one recorded.
        name = metadata_name(path, "" if host in SERVICES_HOSTS else query)
        if body is not None:
            # A POST (Lidarr's `search/fingerprint`): named by its body.
            name = metadata_name(path, body.decode("utf-8", "replace"))
        stored = self.fixtures / "metadata" / host / f"{name}.json"
        status_file = stored.with_suffix(".status")
        if not stored.is_file() and Handler.record_metadata and host not in NEVER_RECORDED:
            self.fetch_upstream(host, path, query, stored, body)
        if not stored.is_file():
            return self.json({"message": "NotFound", "description": f"no fixture {host}/{name}.json"}, f"{host}/{name} (missing)", 404)
        status = int(status_file.read_text()) if status_file.is_file() else 200
        self.reply(status, stored.read_bytes(), "application/json; charset=utf-8", f"{host}/{name}")

    def fetch_upstream(self, host: str, path: str, query: str, stored: Path, body: bytes | None = None) -> None:
        """Ask the real host once and keep the answer as the fixture."""
        url = f"https://{host}{path}" + (f"?{query}" if query else "")
        headers = {"User-Agent": self.headers.get("User-Agent", ""), "Accept": "application/json"}
        if body is not None:
            headers["Content-Type"] = self.headers.get("Content-Type", "application/json")
        request = urllib.request.Request(url, data=body, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                status, body = response.status, response.read()
        except urllib.error.HTTPError as e:
            status, body = e.code, e.read()
        except (urllib.error.URLError, OSError) as e:
            log(f"upstream {url} failed: {e}")
            return
        # A server error is the host failing, not its answer (Cloudflare's
        # 526 when radarr.servarr.com's origin is down): nothing is kept,
        # the request is answered 404 as missing and can be recorded later.
        if status >= 500:
            log(f"upstream {url} answered {status}: not recorded")
            return
        stored.parent.mkdir(parents=True, exist_ok=True)
        try:
            # Pretty-printed so the fixtures diff; the originals parse either.
            body = (json.dumps(json.loads(body), indent=1, ensure_ascii=False) + "\n").encode()
        except ValueError:
            pass
        stored.write_bytes(body)
        if status != 200:
            stored.with_suffix(".status").write_text(f"{status}\n")
        log(f"recorded {url} -> {status}, {len(body)} bytes")

    def tracker(self, host: str, path: str, query: str, body: bytes) -> None:
        """A tracker's answer, by `prowlarr/trackers/routes.json`."""
        base = self.fixtures / "prowlarr" / "trackers"
        q = dict(urllib.parse.parse_qsl(query, keep_blank_values=True))
        cookies = request_cookies(self.headers)
        solver = TRACKERS["solver"]
        if host in TRACKERS["protected"]:
            name, _, value = solver["cookie"].partition("=")
            if cookies.get(name) != value or self.headers.get("User-Agent") != solver["userAgent"]:
                challenge = (base / "challenge.html").read_bytes()
                # `send_response` would add a second `Server` header, and
                # the original looks for `cloudflare` as its only value.
                self.send_response_only(403)
                self.send_header("Date", self.date_time_string())
                self.send_header("Server", "cloudflare")
                self.send_header("Content-Type", "text/html; charset=UTF-8")
                self.send_header("Content-Length", str(len(challenge)))
                self.end_headers()
                self.wfile.write(challenge)
                return self.record(403, f"tracker {host}: challenge")
        form = {}
        if self.command == "POST" and "x-www-form-urlencoded" in (self.headers.get("Content-Type") or ""):
            form = dict(urllib.parse.parse_qsl(body.decode("utf-8", "replace"), keep_blank_values=True))
        for route in TRACKERS["routes"]:
            if route["host"] != host or route.get("method", "GET") != self.command.replace("HEAD", "GET"):
                continue
            if not glob_match(route["path"], path):
                continue
            if any(q.get(k) != v for k, v in route.get("query", {}).items()):
                continue
            if any(form.get(k) != v for k, v in route.get("form", {}).items()):
                continue
            if any(cookies.get(k) != v for k, v in route.get("cookies", {}).items()):
                continue
            if any(self.headers.get(k) != v for k, v in route.get("headers", {}).items()):
                continue
            if "bodyContains" in route and route["bodyContains"] not in body.decode("utf-8", "replace"):
                continue
            status = route.get("status", 200)
            if route.get("torrent"):
                data = synth_torrent(path.rsplit("/", 1)[-1].split(".")[0].upper())
                content_type = "application/x-bittorrent"
            elif "file" in route:
                data = (base / route["file"]).read_bytes()
                content_type = route.get("contentType", "text/html; charset=utf-8")
            else:
                data, content_type = b"", route.get("contentType", "text/html; charset=utf-8")
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            if "location" in route:
                self.send_header("Location", route["location"])
            for cookie in route.get("setCookies", []):
                self.send_header("Set-Cookie", cookie)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(data)
            return self.record(status, f"tracker {host}: {route.get('file', 'torrent' if route.get('torrent') else status)}")
        self.reply(404, b"no route\n", "text/plain", f"tracker {host}: no route")

    def feed(self, name: str, api: str, q: dict[str, str]) -> None:
        """A body the run brought (`POST /mock/feeds`), as an indexer or as it is."""
        body = STATE.feeds.get(f"{name}/{api}", STATE.feeds.get(name))
        if body is None and api.endswith(".nzb"):
            # A host of its own for a download: the originals wait 2 seconds
            # between two requests to the same one.
            body = synth_nzb(api.rsplit("/", 1)[-1].removesuffix(".nzb"))
        if body is None:
            return self.reply(404, b"no feed\n", "text/plain", f"feeds/{name}: none")
        if api and q.get("t") == "caps":
            body = (self.fixtures / "indexers" / "newznab" / "caps.xml").read_bytes()
        elif api and q.get("offset", "0") not in ("", "0"):
            body = EMPTY_RSS.encode()
        self.reply(200, body, "application/rss+xml" if api else "application/json", f"feeds/{name}")

    def indexer(self, kind: str, q: dict[str, str], any_key: bool = False, host: str | None = None) -> None:
        if (q.get("apikey") == "badkey") if any_key else (q.get("apikey") != API_KEY):
            return self.reply(200, ERROR_100.encode(), "application/xml", "error-100")
        name = result_file(q)
        own = self.fixtures / "indexers" / "hosts" / host / name if host else None
        if own is not None and own.is_file():
            return self.reply(200, own.read_bytes(), "application/rss+xml", f"hosts/{host}/{name}")
        path = self.fixtures / "indexers" / kind / name
        if path.is_file():
            return self.reply(200, path.read_bytes(), "application/rss+xml", f"{kind}/{name}")
        empty = self.fixtures / "indexers" / kind / "empty.xml"
        body = empty.read_bytes() if empty.is_file() else EMPTY_RSS.encode()
        self.reply(200, body, "application/rss+xml", f"{kind}/{name} (missing: empty)")

    def download(self, kind: str, filename: str) -> None:
        guid, _, ext = filename.rpartition(".")
        sub = "nzb" if ext == "nzb" else "torrent"
        path = self.fixtures / "indexers" / kind / sub / filename
        if path.is_file():
            body = path.read_bytes()
        elif sub == "nzb":
            body = synth_nzb(guid)
        else:
            body = synth_torrent(guid)
        content_type = "application/x-nzb" if sub == "nzb" else "application/x-bittorrent"
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Disposition", f'attachment; filename="{filename}"')
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        self.record(200, f"{kind}/{sub}/{filename}" + ("" if path.is_file() else " (synthesised)"))


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main() -> None:
    global DOWNLOADS, TV, MOVIES, MUSIC, MEDIA, MUSIC_CLIPS
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--listen", default="127.0.0.1:18989")
    ap.add_argument("--fixtures", default="tests/fixtures", type=Path)
    ap.add_argument("--log", type=Path, help="append one JSON line per request here")
    ap.add_argument("--downloads", default=DOWNLOADS, help="the directory the download clients report and fill (default /downloads)")
    ap.add_argument("--tv", default=TV, help="the TV library location Plex reports (default /tv)")
    ap.add_argument("--movies", default=MOVIES, help="the movie library location Plex reports (default /movies)")
    ap.add_argument("--music", default=MUSIC, help="the music library location Plex reports (default /music)")
    ap.add_argument("--tls-cert", type=Path, help="certificate for the metadata hosts' CONNECT tunnels")
    ap.add_argument("--tls-key", type=Path, help="its private key")
    ap.add_argument("--record-metadata", action="store_true", help="fetch a missing metadata fixture from the real host and keep it")
    ap.add_argument("--forward", action="append", default=[], metavar="HOST=ADDR:PORT",
                    help="pass a plain proxy request for HOST on to a running application at ADDR:PORT")
    ap.add_argument("--forward-quiet", action="append", default=[], metavar="HOST",
                    help="a --forward host whose exchanges are not kept")
    ap.add_argument("--lidarr", action="append", default=[], metavar="HOST", help="play a Lidarr at HOST")
    args = ap.parse_args()
    for spec in args.forward:
        name, _, addr = spec.partition("=")
        a, _, p = addr.rpartition(":")
        FORWARDS[name] = (a or "127.0.0.1", int(p))
    QUIET_FORWARDS.update(args.forward_quiet)
    LIDARR_HOSTS.update(args.lidarr)
    if args.tls_cert:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(args.tls_cert, args.tls_key)
        Handler.tls = context
    Handler.record_metadata = args.record_metadata
    DOWNLOADS = args.downloads.rstrip("/") or "/"
    TV = args.tv.rstrip("/") or "/"
    MOVIES = args.movies.rstrip("/") or "/"
    MUSIC = args.music.rstrip("/") or "/"
    MEDIA = args.fixtures / "media"
    MUSIC_CLIPS = args.fixtures / "music"
    STATE.reset()
    host, _, port = args.listen.rpartition(":")
    Handler.fixtures = args.fixtures
    TRACKERS.update(load_trackers(args.fixtures / "prowlarr" / "trackers"))
    Handler.logfile = args.log
    if args.log:
        args.log.parent.mkdir(parents=True, exist_ok=True)
    server = Server((host or "127.0.0.1", int(port)), Handler)
    log(f"serving {args.fixtures} on {args.listen}; Ctrl-C to stop")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
