#!/usr/bin/env python3
"""Give an original and Unarr the same unusual data, list what differs.

    make compare-unusual-data                 # the four applications
    make compare-unusual-data APP=sonarr      # one
    scripts/compare-unusual-data.py --app sonarr --only library
    scripts/compare-unusual-data.py --app sonarr --against original   # the check of the check

``compare-unusual.py`` alters the requests; this alters what the applications
work on, and shares its report and its known list. Each scene plants the same
data for both sides, starts them, has them work on it and compares what comes
out:

- releases: the feeds of the indexers (dates, sizes, titles, attributes,
  languages) and what a search, its rejections and its scores make of them;
- formats: the patterns and the languages of custom formats;
- library: links, missing and unreadable folders, odd names, two files for one
  item, media information, and what the library has after a rescan;
- files: the same oddities under an import, a rename, a move and a deletion,
  with and without a recycle bin;
- state: what the database can hold and no page would save (dates missing or
  far, ids of nothing, releases held back, disabled lists and indexers), and
  every list and page that reads it;
- broken: the rows a whole list fails for, a few at each start;
- queue: releases held back and blocklisted, downloads that end in every way,
  and Clean Library at each of its levels.

A case is one value of one class, in an item of its own: a release, a series,
a movie, an artist. Each side has its own copy of the database, its own disk
(a mount namespace with its own /tv, /movies, /music and /downloads) and its
own mock. A scene with a difference that is not known is run a second time
from fresh copies, and only what differs again counts.

The report is ``.cache/compare-unusual-data/<app>/report.md``.
"""

from __future__ import annotations

import argparse
import contextlib
import datetime
import importlib.util
import itertools
import json
import os
import re
import shlex
import shutil
import signal
import sqlite3
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from xml.sax.saxutils import escape, quoteattr

SCRIPTS = Path(__file__).resolve().parent


def load_script(name: str):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


unusual = load_script("compare-unusual")
# Here the dates are the subject, and the feeds' do not move with the clock.
unusual.VOLATILE.discard("publishDate")

REPO, APPS, API, MOCK, SECOND_MOCK = unusual.REPO, unusual.APPS, unusual.API, unusual.MOCK, unusual.SECOND_MOCK
Case, Difference = unusual.Case, unusual.Difference
KEY = "0123456789abcdef0123456789abcdef"
DISKS = ("tv", "movies", "music", "downloads")
ROOT = {"sonarr": "/tv", "radarr": "/movies", "lidarr": "/music"}
MARKER = ".unarr-fixture"
RANKS = ["The files or the library differ", "A decision differs", "Another answer differs"]
FILES, DECISION, ANSWER = range(3)


def log(*a) -> None:
    print("[unusual-data]", *a, file=sys.stderr, flush=True)


# ----------------------------------------------------------- what is planted

class Stage:
    """What both sides are given: the changes to the database, the files, the
    feeds, and which case each item is about."""

    def __init__(self, app: str, db: sqlite3.Connection, port: int, now: datetime.datetime):
        self.app, self.db, self.port, self.now = app, db, port, now
        self.feeds: dict[str, str] = {}
        self.disk: list[tuple] = []  # what `lay` puts there
        self.labels: dict[str, str] = {}  # slug: the case's name
        self.ids: dict[str, int] = {}  # slug: the item's id
        self.round = 0  # of a scene that starts the servers more than once
        self.vars: dict[str, object] = {}
        self.templates: dict[str, dict] = {}  # rows to copy whose table was emptied

    def slug(self, label: str) -> str:
        """A name for one case that any text of its item can carry."""
        slug = f"case{len(self.labels) + 1:03d}x"
        self.labels[slug] = label
        return slug

    def row(self, table: str, where: str = "1", *args) -> dict:
        if where == "1" and table in self.templates:
            return self.templates[table]
        cursor = self.db.execute(f'SELECT * FROM "{table}" WHERE {where} LIMIT 1', args)
        found = cursor.fetchone()
        if found is None:
            raise LookupError(f"{table}: no row where {where} {args}")
        return dict(zip([d[0] for d in cursor.description], found))

    def add(self, table: str, row: dict, **changes) -> int:
        """A copy of a row with some columns changed, under a new id; a value
        that is a dict or a list is stored as the originals store it."""
        row = {**row, "Id": None, **changes}
        row = {k: json.dumps(v) if isinstance(v, (dict, list)) else v for k, v in row.items()}
        names = ", ".join(f'"{k}"' for k in row)
        return self.db.execute(f'INSERT INTO "{table}" ({names}) VALUES ({", ".join("?" * len(row))})', list(row.values())).lastrowid

    def config(self, key: str, value: str) -> None:
        self.db.execute("DELETE FROM Config WHERE Key = ?", (key,))
        self.db.execute("INSERT INTO Config (Key, Value) VALUES (?, ?)", (key, value))

    def date(self, **ago) -> str:
        """A moment before now, as the originals' databases write it."""
        return (self.now - datetime.timedelta(**ago)).strftime("%Y-%m-%d %H:%M:%SZ")

    def indexer(self, name: str, torrent: bool = False, **changes) -> int:
        """An indexer that answers the feed of that name."""
        kind = "Torznab" if torrent else "Newznab"
        row = self.row("Indexers", "Implementation = ?", kind)
        settings = {**json.loads(row["Settings"]), "baseUrl": f"http://{name}.feeds", "apiPath": "/api", "apiKey": KEY}
        switches = {k: 1 for k in ("EnableRss", "EnableAutomaticSearch", "EnableInteractiveSearch", "Enable") if k in row}
        extra = {"Added": "2026-01-01 00:00:00Z", "Redirect": 0} if self.app == "prowlarr" else {}
        return self.add("Indexers", row, **{"Name": name, "Settings": settings, "Priority": 25, "Tags": [], "DownloadClientId": 0,
                                            **switches, **extra, **changes})


LONG_AGO = 1_000_000_000  # a moment of 2001


def lay(root: Path, files: list[tuple]) -> None:
    """Puts the files of a stage under one side's disks: `("file", path,
    source or bytes)`, `("link", path, target)`, `("dir", path)`, `("mode",
    path, mode)`, `("time", path, seconds)`; the modes last, since they can
    close a folder."""
    for kind, path, *rest in sorted(files, key=lambda f: ("mode", "time").index(f[0]) + 1 if f[0] in ("mode", "time") else 0):
        place = root / path.lstrip("/")
        if kind == "dir":
            place.mkdir(parents=True, exist_ok=True)
        elif kind == "mode":
            place.chmod(rest[0])
        elif kind == "time":
            os.utime(place, (rest[0], rest[0]))
        else:
            place.parent.mkdir(parents=True, exist_ok=True)
            if kind == "link":
                place.symlink_to(rest[0])
            else:
                place.write_bytes(rest[0] if isinstance(rest[0], bytes) else rest[0].read_bytes())


def tree(root: Path) -> dict[str, str]:
    """Every file, folder and link of one side's disks, links not followed:
    `{path: what it is}`. A name that is no text is shown with escapes."""
    out: dict[str, str] = {}

    def walk(folder: Path) -> None:
        for entry in sorted(os.scandir(folder), key=lambda e: e.name):
            path = "/" + os.path.relpath(entry.path, root)
            shown = path.encode(errors="surrogateescape").decode(errors="backslashreplace")
            if entry.name == MARKER:
                continue
            if entry.is_symlink():
                out[shown] = f"link to {os.readlink(entry.path)}"
            elif entry.is_dir():
                out[shown] = f"folder {entry.stat().st_mode & 0o7777:o}"
                walk(Path(entry.path))
            else:
                out[shown] = f"file of {entry.stat().st_size} bytes, {entry.stat().st_mode & 0o7777:o}" + (", dated long ago" if entry.stat().st_mtime < LONG_AGO + 1 else "")
    walk(root)
    return out


# ----------------------------------------------------------------- the feeds

class Raw(str):
    """Text that goes into a feed as it is, markup included."""


def element(name: str, value) -> str:
    return "" if value is None else f"<{name}>{value if isinstance(value, Raw) else escape(str(value))}</{name}>\n"


@dataclass
class Item:
    """One release of a feed: what differs from a usual one. An attribute or a
    part that is None is left out; `more` is markup of its own."""

    label: str
    parts: dict = field(default_factory=dict)
    attrs: dict = field(default_factory=dict)
    more: str = ""


USUAL_DATE = "Fri, 10 Jan 2025 03:12:05 +0000"
USUAL_SIZE = 2684354560


def item_xml(item: Item, slug: str, title: str, port: int, torrent: bool = False) -> str:
    base = f"http://127.0.0.1:{port}/{'torznab' if torrent else 'newznab'}"
    link = f"{base}/download/{slug}.{'torrent' if torrent else 'nzb'}"
    parts = {"title": title, "guid": f"{base}/details/{slug}", "link": link, "comments": f"{base}/details/{slug}#comments",
             "pubDate": USUAL_DATE, "length": USUAL_SIZE, "type": "application/x-bittorrent" if torrent else "application/x-nzb",
             "url": link, **item.parts}
    attrs = {"category": 5040, "size": USUAL_SIZE, **({"seeders": 10, "peers": 12} if torrent else {"grabs": 12}), **item.attrs}
    prefix = "torznab" if torrent else "newznab"
    out = "".join(element(name, parts[name]) for name in ("title", "guid", "link", "comments", "pubDate"))
    if parts["url"] is not None:
        length = "" if parts["length"] is None else f" length={quoteattr(str(parts['length']))}"
        out += f"<enclosure url={quoteattr(parts['url'])}{length} type={quoteattr(parts['type'])}/>\n"
    for name, value in attrs.items():
        for one in value if isinstance(value, list) else [value]:
            if one is not None:
                out += f"<{prefix}:attr name={quoteattr(name)} value={quoteattr(str(one))}/>\n"
    return f"<item>\n{out}{item.more}</item>\n"


NAMESPACES = ('xmlns:atom="http://www.w3.org/2005/Atom" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/" '
              'xmlns:torznab="http://torznab.com/schemas/2015/feed"')


def feed_xml(items: str, head: str = '<?xml version="1.0" encoding="UTF-8"?>\n') -> str:
    return f'{head}<rss version="2.0" {NAMESPACES}>\n<channel><title>Unusual</title>\n{items}</channel></rss>\n'


# The ways a feed writes a date, by class: `(case, text)`.
DATES = [
    ("RFC 822", USUAL_DATE), ("RFC 822 without seconds", "Fri, 10 Jan 2025 03:12 +0000"),
    ("RFC 822 without the day's name", "10 Jan 2025 03:12:05 +0000"), ("RFC 822, wrong day's name", "Mon, 10 Jan 2025 03:12:05 +0000"),
    ("RFC 822, full names", "Friday, 10 January 2025 03:12:05 +0000"), ("RFC 822, no comma", "Fri 10 Jan 2025 03:12:05 +0000"),
    ("RFC 822, one digit", "Sun, 5 Jan 2025 3:02:05 +0000"), ("RFC 822, lower case", "fri, 10 jan 2025 03:12:05 +0000"),
    ("RFC 822, month in another language", "ven, 10 gen 2025 03:12:05 +0000"), ("RFC 822, no such month", "Fri, 10 Foo 2025 03:12:05 +0000"),
    ("RFC 850", "Friday, 10-Jan-25 03:12:05 GMT"), ("asctime", "Fri Jan 10 03:12:05 2025"), ("asctime with a zone", "Fri Jan 10 03:12:05 UTC 2025"),
    *((f"zone {z}", f"Fri, 10 Jan 2025 03:12:05 {z}") for z in ("GMT", "UTC", "UT", "Z", "z", "gmt", "EST", "PDT", "CET", "A", "Europe/Rome")),
    *((f"offset {z}", f"Fri, 10 Jan 2025 03:12:05 {z}") for z in ("+0100", "-0500", "+01:00", "+1", "+01", "+0530", "-0000", "+1400", "+1401", "-1400", "+1500", "+0160", "GMT+1", "GMT+0100")),
    ("no space before the offset", "Fri, 10 Jan 2025 03:12:05+0100"), ("offset and name", "Fri, 10 Jan 2025 03:12:05 +0100 (CET)"),
    ("no zone", "Fri, 10 Jan 2025 03:12:05"), ("no time", "Fri, 10 Jan 2025"), ("time alone", "03:12:05"), ("month and year alone", "Jan 2025"),
    ("day and month alone", "10 Jan"), ("year alone", "2025"),
    ("PM", "Fri, 10 Jan 2025 3:12 PM"), ("12 AM", "Fri, 10 Jan 2025 12:12:05 AM"), ("13 PM", "Fri, 10 Jan 2025 13:12:05 PM"), ("13 AM", "Fri, 10 Jan 2025 13:12:05 AM"),
    ("hour 24", "Fri, 10 Jan 2025 24:00:00 +0000"), ("hour 25", "Fri, 10 Jan 2025 25:12:05 +0000"), ("minute 60", "Fri, 10 Jan 2025 03:60:05 +0000"),
    ("second 60", "Fri, 10 Jan 2025 03:12:60 +0000"), ("fraction", "Fri, 10 Jan 2025 03:12:05.123 +0000"),
    ("fraction of 7 digits", "2025-01-10T03:12:05.1234567Z"), ("fraction of 9 digits", "2025-01-10T03:12:05.123456789Z"), ("fraction after a comma", "2025-01-10T03:12:05,123Z"),
    ("ISO", "2025-01-10T03:12:05Z"), ("ISO without a zone", "2025-01-10T03:12:05"), ("ISO with an offset", "2025-01-10T03:12:05+01:00"),
    ("ISO with a space", "2025-01-10 03:12:05"), ("ISO with a space and an offset", "2025-01-10 03:12:05 +0100"), ("ISO, lower case", "2025-01-10t03:12:05z"),
    ("ISO without seconds", "2025-01-10T03:12Z"), ("ISO day", "2025-01-10"), ("ISO day of one digit", "2025-1-5"), ("ISO basic", "20250110T031205Z"),
    ("ISO basic day", "20250110"), ("ISO week", "2025-W02-5"), ("ISO day of the year", "2025-010"), ("year first, slashes", "2025/01/10 03:12:05"),
    ("month first", "01/10/2025 03:12:05"), ("day first, cannot be a month", "25/12/2024 03:12:05"), ("month first, cannot be a day", "12/25/2024 03:12:05"),
    ("dots", "10.01.2025 03:12:05"), ("dots, day first", "25.12.2024 03:12:05"), ("dashes", "10-01-2025 03:12:05"), ("month's name first", "Jan 10, 2025 03:12:05"),
    ("dashes and a name", "10-Jan-2025 03:12:05"), ("underscores", "2025_01_10 03:12:05"),
    ("30 February", "Sun, 30 Feb 2025 03:12:05 +0000"), ("29 February", "Thu, 29 Feb 2024 03:12:05 +0000"), ("29 February of a common year", "2025-02-29T03:12:05Z"),
    ("31 April", "2025-04-31"), ("day 0", "2025-01-00"), ("day 32", "32 Jan 2025 03:12:05 +0000"), ("month 0", "2025-00-10"), ("month 13", "2025-13-10"),
    *((f"year of two digits, {y}", f"10 Jan {y} 03:12:05 +0000") for y in ("00", "25", "29", "30", "49", "50", "99")),
    ("year of three digits", "10 Jan 025 03:12:05 +0000"), ("year of five digits", "10 Jan 12025 03:12:05 +0000"), ("year 0", "0000-01-10T03:12:05Z"),
    ("first day", "0001-01-01T00:00:00Z"), ("first day, before it in UTC", "0001-01-01T00:00:00+01:00"), ("second day", "0001-01-02T00:00:00Z"),
    ("last second", "9999-12-31T23:59:59Z"), ("last second, after it in UTC", "9999-12-31T23:59:59-01:00"),
    ("last second before 1970", "Wed, 31 Dec 1969 23:59:59 +0000"), ("first second of 1970", "Thu, 01 Jan 1970 00:00:00 +0000"), ("1900", "Mon, 01 Jan 1900 00:00:00 +0000"),
    ("after 2038", "Tue, 19 Jan 2038 03:14:08 +0000"), ("far future", "Thu, 10 Jan 2099 03:12:05 +0000"),
    ("seconds since 1970", "1736478725"), ("milliseconds since 1970", "1736478725000"), ("0", "0"), ("words", "yesterday"), ("text", "zz"),
    ("spaces around", f"  {USUAL_DATE}  "), ("two spaces within", "Fri,  10  Jan  2025  03:12:05  +0000"), ("line break within", "Fri, 10 Jan 2025\n03:12:05 +0000"),
    ("no-break space", "Fri, 10 Jan 2025\u00a003:12:05 +0000"), ("Arabic digits", "\u0661\u0660 Jan 2025 03:12:05 +0000"), ("text after", f"{USUAL_DATE} zz"),
]
# Dates that make the originals give up the whole feed: one feed for each.
DATES_ALONE = [("date missing", None), ("date empty", ""), ("date of spaces", "   ")]

INT_MAX, LONG_MAX = 2**31 - 1, 2**63 - 1
SIZES = [  # `(case, size attribute, the enclosure's length)`; None: left out
    ("both", USUAL_SIZE, USUAL_SIZE), ("attribute alone", USUAL_SIZE, None), ("length alone", None, USUAL_SIZE), ("missing", None, None),
    ("the two differ", USUAL_SIZE, 1000), ("0", 0, 0), ("attribute 0, length usual", 0, USUAL_SIZE), ("1", 1, 1), ("-1", -1, -1),
    ("largest of 32 bits", INT_MAX, INT_MAX), ("above 32 bits", INT_MAX + 1, INT_MAX + 1), ("above 32 bits unsigned", 2**32, 2**32),
    ("50 GB", 50 * 2**30, 50 * 2**30), ("largest of 64 bits", LONG_MAX, LONG_MAX), ("above 64 bits", LONG_MAX + 1, LONG_MAX + 1),
    ("attribute above 64 bits, length usual", LONG_MAX + 1, USUAL_SIZE), ("text", "zz", "zz"), ("text, length usual", "zz", USUAL_SIZE), ("empty", "", ""),
    ("with a unit", "2.5 GB", None), ("fraction", "2684354560.5", None), ("thousands separated", "2,684,354,560", None),
    ("spaces around", f" {USUAL_SIZE} ", None), ("plus sign", f"+{USUAL_SIZE}", None), ("exponent", "2e9", None), ("leading zeros", "0002684354560", None),
    ("length text", None, "zz"), ("length empty", None, ""), ("length negative", None, -5),
]


def odd_items(title: str) -> list[Item]:
    """The classes of the rest of an item: title, guid, links, attributes."""
    return [
        Item("title empty", {"title": ""}), Item("title missing", {"title": None}), Item("title of spaces", {"title": "   "}),
        Item("title with spaces around", {"title": f"  {title}  "}), Item("title with a line break", {"title": title.replace("1080p", "1080p\n")}),
        Item("title in CDATA", {"title": Raw(f"<![CDATA[{title}]]>")}), Item("title escaped twice", {"title": title + " &amp; co"}),
        Item("title with an HTML entity", {"title": Raw(title + " caf&eacute;")}), Item("title with an unknown entity", {"title": Raw(title + " &zork; x")}),
        Item("title with a bare ampersand", {"title": Raw(title + " a & b")}), Item("title with a control character", {"title": Raw(title + "&#x1F;")}),
        Item("title with a numeric entity", {"title": Raw(title + " &#233;")}), Item("title with an emoji", {"title": title + " \U0001F600"}),
        Item("title in Cyrillic", {"title": "\u041f\u0440\u0438\u043c\u0435\u0440 / " + title}), Item("title of 600 characters", {"title": title + ".x" * 280}),
        Item("title that is no release", {"title": "nothing to see here"}), Item("title with markup", {"title": Raw(f"<b>{title}</b>")}),
        Item("title twice", more=element("title", "Another.Title.S09E09.720p.HDTV-ZZ")),
        Item("guid missing", {"guid": None}), Item("guid empty", {"guid": ""}), Item("guid that is no address", {"guid": "zz"}),
        Item("link missing", {"link": None}), Item("link empty", {"link": ""}), Item("comments missing", {"comments": None}),
        Item("enclosure missing", {"url": None}), Item("enclosure without an address", {"url": ""}), Item("enclosure address relative", {"url": "/newznab/download/relative.nzb"}),
        Item("enclosure address not valid", {"url": "http://[zz"}), Item("enclosure of another type", {"type": "text/plain"}),
        Item("two enclosures", more='<enclosure url="http://127.0.0.1/second" length="5" type="application/x-nzb"/>\n'),
        Item("no attribute at all", attrs={"category": None, "size": None, "grabs": None, "seeders": None, "peers": None}),
        Item("attribute without a value", attrs={"size": None}, more='<newznab:attr name="size"/>\n<torznab:attr name="size"/>\n'),
        Item("attribute without a name", more='<newznab:attr value="5"/>\n<torznab:attr value="5"/>\n'),
        Item("attribute twice", attrs={"size": [USUAL_SIZE, 1000]}), Item("attribute name in other case", attrs={"size": None, "SIZE": 1000000000}),
        Item("usenetdate wins", attrs={"usenetdate": "Sat, 11 Jan 2025 00:00:00 +0000"}), Item("usenetdate not a date", attrs={"usenetdate": "zz"}),
        Item("usenetdate empty", attrs={"usenetdate": ""}), Item("usenetdate without pubDate", {"pubDate": None}, {"usenetdate": USUAL_DATE}),
        *(Item(f"{name} {case}", attrs={name: value}) for name in ("tvdbid", "rageid", "tmdbid", "tvmazeid", "imdb", "imdbid", "grabs", "files")
          for case, value in [("0", 0), ("-1", -1), ("text", "zz"), ("too large", INT_MAX + 1), ("of another", 999)]),
        Item("imdb with tt", attrs={"imdb": "tt0903747"}), Item("imdbid with tt", attrs={"imdbid": "tt0903747"}),
        *(Item(f"category {case}", attrs={"category": value}) for case, value in [("missing", None), ("text", "zz"), ("0", 0), ("two", [5000, 5040]), ("unknown", 123456), ("of its own", 100001)]),
        *(Item(f"flag {name} {value}", attrs={name: value}) for name in ("prematch", "haspretime", "nuked") for value in ("0", "1", "yes")),
        *(Item(f"language {case}", attrs={"language": value}) for case, value in [
            ("by name", "Italian"), ("by two letters", "it"), ("by three letters", "ita"), ("lower case", "italian"), ("upper case", "ITALIAN"), ("by its country", "it-IT"),
            ("Brazilian Portuguese", "Portuguese (Brazil)"), ("pt-br", "pt-br"), ("Arabic", "Arabic"), ("Chinese", "Chinese"), ("Norwegian", "Norwegian"), ("nob", "nob"),
            ("two in one", "Italian, French"), ("two attributes", ["Italian", "French"]), ("with an unknown", "Italian, zz"), ("unknown", "zz"), ("Unknown", "Unknown"), ("Original", "Original"),
            ("Any", "Any"), ("empty", ""), ("slash", "Italian/French"), ("in its own words", "Italiano")]),
        Item("language as an element", more="<language>Italian</language>\n"),
    ]


TORRENT_ITEMS = [
    Item("torrent as usual"), *(Item(f"{name} {case}", attrs={name: value}) for name in ("seeders", "peers", "leechers")
                                for case, value in [("missing", None), ("0", 0), ("-1", -1), ("text", "zz"), ("empty", ""), ("too large", INT_MAX + 1), ("fraction", "1.5")]),
    Item("fewer peers than seeders", attrs={"seeders": 10, "peers": 3}), Item("torrent size missing", {"length": None}, {"size": None}),
    Item("torrent size as an element", {"length": None}, {"size": None}, "<size>1000000000</size>\n"),
    *(Item(f"infohash {case}", attrs={"infohash": value}) for case, value in [("usual", "A" * 40), ("lower case", "ab" * 20), ("short", "abc"), ("empty", "")]),
    Item("magnet address", attrs={"magneturl": "magnet:?xt=urn:btih:" + "B" * 40 + "&dn=zz"}), Item("magnet address empty", attrs={"magneturl": ""}),
    Item("magnet in the enclosure", {"url": "magnet:?xt=urn:btih:" + "C" * 40}), Item("magnet in the link", {"link": "magnet:?xt=urn:btih:" + "D" * 40, "url": None}),
    *(Item(f"downloadvolumefactor {v or 'empty'}", attrs={"downloadvolumefactor": v}) for v in ("0", "0.0", "0.5", "0.25", "0.75", "1", "2", "-1", "zz", "", "0,5")),
    *(Item(f"uploadvolumefactor {v}", attrs={"uploadvolumefactor": v}) for v in ("0", "2", "1.5", "zz")),
    Item("factors 0 and 2", attrs={"downloadvolumefactor": "0", "uploadvolumefactor": "2"}),
    *(Item(f"minimumratio {v}", attrs={"minimumratio": v}) for v in ("0", "1.5", "zz")), *(Item(f"minimumseedtime {v}", attrs={"minimumseedtime": v}) for v in ("0", "172800", "zz")),
    *(Item(f"tag {v}", attrs={"tag": v}) for v in ("freeleech", "internal", "scene", "zz")), Item("prematch 1 on a torrent", attrs={"prematch": 1}),
]


def whole_feeds(item: str) -> list[tuple[str, str]]:
    """The classes of a feed as a whole, each an indexer of its own; `item` is
    a usual release."""
    usual = feed_xml(item)
    return [
        ("with a DOCTYPE", usual.replace("<rss", '<!DOCTYPE rss SYSTEM "http://127.0.0.1/x.dtd">\n<rss', 1)),
        ("with a DOCTYPE that defines an entity", usual.replace("<rss", '<!DOCTYPE rss [<!ENTITY zz "yy">]>\n<rss', 1)),
        ("with a byte order mark", "\ufeff" + usual), ("without the XML line", feed_xml(item, "")), ("with a line before the XML", "\n" + usual),
        ("with a comment", usual.replace("<channel>", "<!-- zz -->\n<channel>")), ("with a comment in an item", usual.replace("<title>", "<!-- zz --><title>")),
        ("empty", ""), ("not XML", "zz"), ("cut short", usual[:-40]), ("HTML", "<html><body>zz</body></html>"), ("without a channel", "<rss version='2.0'></rss>"),
        ("without items", feed_xml("")), ("with another root", usual.replace("<rss", "<zz").replace("</rss>", "</zz>")), ("in capitals", usual.replace("item>", "ITEM>")),
        ("with an unknown prefix", usual.replace("newznab:attr", "zz:attr")),
        ("with another address for the prefix", usual.replace("http://www.newznab.com/DTD/2010/feeds/attributes/", "http://example.invalid/")),
        ("with items beside the channel", usual.replace("</channel>", "").replace("<item>", "</channel><item>", 1)), ("said to be UTF-16", usual.replace("UTF-8", "UTF-16")),
        ("error 100", '<error code="100" description="Incorrect user credentials"/>'), ("error 500", '<error code="500" description="Request limit reached"/>'),
        ("error without a code", '<error description="zz"/>'), ("error of text", '<error code="zz" description="zz"/>'),
    ]


# The languages and the like that a title names.
TOKENS = ["", "iTA", "ITA.ENG", "iTALiAN", "ENG", "MULTi", "MULTI.VF2", "FRENCH", "TRUEFRENCH", "VFF", "VOSTFR", "German", "German.DL", "GERMAN.ML", "Dual.Audio", "DUAL", "LATINO", "SPANISH",
          "CASTELLANO", "PORTUGUESE", "PT-BR", "Dublado", "RUS", "UKR", "Rus.Ukr.Eng", "JAPANESE", "KOREAN", "CHINESE", "CHS", "[Eng Jap]", "HINDI", "Hindi.Tamil.Telugu", "NORDiC", "SWEDiSH",
          "DANiSH", "FLEMISH", "DUTCH", "PL", "PLDUB", "POLISH", "CZ", "SK", "HUN", "GREEK", "HEBREW", "ARABIC", "TURKISH", "THAI", "ViETNAMESE", "ROMANiAN", "Bulgarian", "PERSIAN", "BENGALI",
          "LT", "LV", "EST", "Catalan", "URDU", "Unknown", "Original", "ESP.ENG.ITA", "\u4e2d\u6587", "\u0420\u0443\u0441\u0441\u043a\u0438\u0439"]


# ------------------------------------------------------------------- the run

@dataclass
class Seen:
    """What the two sides had for one case of one look."""

    look: str  # such as "search"
    label: str
    path: str
    rank: int
    values: list  # one a side; ABSENT when it had none


ABSENT = "<absent>"


class Run:
    """One scene on two started servers."""

    def __init__(self, app: str, pair, stage: Stage, roots: tuple[Path, Path], problems: list[str]):
        self.app, self.pair, self.stage, self.roots, self.problems = app, pair, stage, roots, problems
        self.api = API[app]
        self.seen: dict[tuple[str, str], Seen] = {}
        self.slugs: dict[str, list[str]] = {}
        for slug, label in stage.labels.items():
            self.slugs.setdefault(label, []).append(slug)

    # -- asking
    def get(self, path: str) -> tuple:
        return self.pair.ask("GET", self.api + path)

    def send(self, method: str, path: str, body=None) -> tuple:
        raw = None if body is None else json.dumps(body).encode()
        return self.pair.one(0, method, self.api + path, raw), self.pair.one(1, method, self.api + path, raw)

    def each(self, method: str, path: str, bodies: tuple) -> tuple:
        """Another body for each side: what one of them answered before."""
        return tuple(self.pair.one(i, method, self.api + path, json.dumps(b).encode()) for i, b in enumerate(bodies))

    def command(self, *bodies: dict, seconds: float = 120) -> tuple:
        """Runs a command (one body, or one a side) on both and waits for its
        end: the status and the message it ended with."""
        bodies = bodies * 2 if len(bodies) == 1 else bodies
        started = self.each("POST", "/command", bodies)
        out = []
        for i, answer in enumerate(started):
            end = time.monotonic() + seconds
            body = answer.body
            while answer.status == 201 and isinstance(body, dict) and body.get("status") in ("queued", "started"):
                if time.monotonic() > end:
                    body = {**body, "status": "still running"}
                    break
                time.sleep(0.1)
                body = self.pair.one(i, "GET", f"{self.api}/command/{answer.body['id']}").body
            out.append({"status": body.get("status"), "result": body.get("result")} if isinstance(body, dict) else unusual.said(answer))
        return tuple(out)

    def settle(self, seconds: float = 60) -> None:
        """Until neither side has a command left to run."""
        for i in (0, 1):
            end = time.monotonic() + seconds
            while any(c.get("status") in ("queued", "started") for c in self.pair.one(i, "GET", f"{self.api}/command").body or [] if isinstance(c, dict)):
                if time.monotonic() > end:
                    self.problems.append(f"{self.pair.sides[i].name}: its commands had not ended after {seconds:.0f} s")
                    break
                time.sleep(0.1)

    # -- noting
    def note(self, look: str, label: str, path: str, rank: int, values: tuple) -> None:
        # The case's own name in a text says nothing, and keeps like from like.
        for slug in self.slugs.get(label, []):
            values = tuple(json.loads(json.dumps(v).replace(slug, "N"), parse_float=lambda x: int(float(x)) if float(x).is_integer() else float(x)) for v in values)
        if path and not path.startswith("/feed/"):
            path = self.api + path
        self.seen[(look, label)] = Seen(look, label, path, rank, list(values))

    def whole(self, look: str, label: str, path: str, rank: int = ANSWER, clean=None) -> None:
        """One answer, compared as it is."""
        answers = self.get(path)
        self.note(look, label, path, rank, tuple(answered(a, clean) for a in answers))

    def split(self, look: str, path: str, rank: int = DECISION, clean=None, items=None, key=None, answers: tuple | None = None) -> None:
        """A list, each of its items compared as the case it carries (in what
        `key` takes from it); an answer that is no list is a case of its own."""
        answers = answers or self.get(path)
        found: list[dict[str, list]] = [{}, {}]
        for i, answer in enumerate(answers):
            listed = items(answer.body) if items and answer.status == 200 else answer.body
            if answer.status != 200 or not isinstance(listed, list):
                found[i]["the whole list"] = [unusual.said(answer) if answer.status != 200 else listed]
                continue
            for item in listed:
                for label in self.cases_of(key(item) if key else item):
                    found[i].setdefault(label, []).append(clean(item) if clean else item)
        for label in {**found[0], **found[1]}:
            self.note(look, label, path, rank, tuple(one_or_all(f.get(label)) for f in found))

    def cases_of(self, item) -> list[str]:
        """The cases an item is about: the slugs in its text."""
        text = item if isinstance(item, str) else json.dumps(item)
        return [self.stage.labels[s] for s in dict.fromkeys(re.findall(r"case\d{3}x", text)) if s in self.stage.labels]

    def disk(self, look: str, rank: int = FILES) -> None:
        """What is on each side's disks, by the case in the path."""
        trees = [tree(root) for root in self.roots]
        for label, slugs in self.slugs.items():
            values = tuple({p: v for p, v in t.items() if any(s in p for s in slugs)} for t in trees)
            if any(values):
                self.note(look, label, "", rank, values)


def answered(answer, clean=None):
    if answer.status != 200:
        return unusual.said(answer)
    return clean(answer.body) if clean else answer.body


def one_or_all(items: list | None):
    if items is None:
        return ABSENT
    return items[0] if len(items) == 1 else sorted(items, key=lambda x: json.dumps(x, sort_keys=True))


def words(value) -> str:
    """A value short enough for a line of the report."""
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    return text if len(text) <= 90 else text[:87] + "\u2026"


def changes(a, b) -> list[tuple]:
    """What differs between two answers: `(field, where, the original's,
    Unarr's)`. In a table by path a line that one side alone has is one thing,
    and a field is the same whatever the path."""
    if isinstance(a, dict) and isinstance(b, dict) and any(re.search("[/.]", k) for k in {**a, **b}):
        out = []
        for path in {**a, **b}:
            if path not in a or path not in b:
                out.append(("only the original has it" if path in a else "only Unarr has it", path, *("there" if path in side else ABSENT for side in (a, b))))
            elif isinstance(a[path], (dict, list)) and isinstance(b[path], (dict, list)):
                out += [(field, f"{path}: {where}", x, y) for field, where, x, y in changes(a[path], b[path])]
            elif not unusual.same(a[path], b[path]):
                out.append(("the value", path, a[path], b[path]))
        return out
    before, after = unusual.flat(a), unusual.flat(b)
    return [(unusual.without_index(k), k, before.get(k, ABSENT), after.get(k, ABSENT)) for k in unusual.delta(a, b)]


def differences_of(seen: list[Seen], method: str = "GET") -> list:
    """One difference for each case that is not the same on both sides, in the
    words of the report: which fields differ, and what each side had."""
    out = []
    for s in seen:
        a, b = s.values
        if json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True):
            continue
        case = Case(s.label, method, s.path, s.look)
        if all(isinstance(x, list) and all(isinstance(v, str) for v in x) for x in (a, b)):
            extra = [sorted(set(x) - set(y)) for x, y in ((a, b), (b, a))]
            original, unarr = (words("also: " + ", ".join(e)) if e else "none of those" for e in extra)
            cause = (s.look, *("more" if e else "less" for e in extra))
        elif isinstance(a, (dict, list)) and isinstance(b, (dict, list)):
            changed = changes(a, b)
            if not changed:
                continue
            fields = sorted({field for field, *_ in changed})
            case.field = ", ".join(fields[:6]) + (", \u2026" if len(fields) > 6 else "")
            original, unarr = ("; ".join(f"{c[1]} = {words(c[i])}" for c in changed[:3]) + ("; \u2026" if len(changed) > 3 else "") for i in (2, 3))
            cause = (s.look, f"one {case.field}", "another")
        else:
            original, unarr = words(a), words(b)
            kinds = [x if x == ABSENT or isinstance(x, str) and re.match(r"\d{3}\b|no answer", x) else "an answer" for x in (a, b)]
            cause = (s.look, *(re.sub(r"^(\d{3}).*", r"\1", k) for k in kinds))
        out.append(Difference(case, original, unarr, s.rank, cause))
    return out


def repeated(first: list, second: list) -> list:
    """The differences of the first run that the second had too."""
    again = {(d.case.route, d.case.name, d.case.field, d.cause) for d in second}
    return [d for d in first if (d.case.route, d.case.name, d.case.field, d.cause) in again]


# ---------------------------------------------------------- scene: releases

def plant_nothing_else(stage: Stage) -> None:
    """The fixture's own providers go: none of their hosts exists."""
    tables = {r[0] for r in stage.db.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
    stage.vars["indexers"] = [stage.row("Indexers", "Implementation = ?", kind) for kind in ("Newznab", "Torznab")]
    for table in ("Indexers", "IndexerStatus", "DownloadClients", "DownloadClientStatus", "Notifications", "ImportLists", "ImportListItems", "Applications",
                  "ApplicationStatus", "ApplicationIndexerMapping", "IndexerProxies"):
        if table in tables:
            stage.db.execute(f'DELETE FROM "{table}"')


TITLES = {
    "sonarr": "The.Pitt.S01E01.{}1080p.WEB-DL.DDP5.1.H.264-GRP",
    "radarr": "The.Holdovers.2023.{}1080p.WEB-DL.DDP5.1.H.264-GRP",
    "lidarr": "Franz.Ferdinand-Always.Ascending-{}WEB-FLAC-2018-GRP",
    "prowlarr": "Some.Show.S01E01.{}1080p.WEB-DL.DDP5.1.H.264-GRP",
}


def plant_releases(stage: Stage) -> None:
    app, title = stage.app, TITLES[stage.app]
    template = {t: stage.row("Indexers", "Implementation = ?", t) for t in ("Newznab", "Torznab")}
    plant_nothing_else(stage)
    row = stage.row
    stage.row = lambda table, where="1", *args: template[args[0]] if table == "Indexers" else row(table, where, *args)

    def feed(name: str, items: list[Item], torrent: bool = False) -> None:
        """An indexer with those releases; no more than a page of them."""
        for at in range(0, len(items), 90):
            text = ""
            for item in items[at:at + 90]:
                slug = stage.slug(f"{name}: {item.label}")
                text += item_xml(item, slug, title.format(""), stage.port, torrent)
            page = f"{name.replace(' ', '-')}-{at // 90}"
            stage.feeds[page] = feed_xml(text)
            stage.indexer(page, torrent)

    feed("date", [Item(case, {"pubDate": text}) for case, text in DATES])
    for case, text in DATES_ALONE:
        feed(case, [Item("the release", {"pubDate": text}), Item("the one after")])
    feed("size", [Item(case, {"length": length}, {"size": size}) for case, size, length in SIZES])
    feed("item", odd_items(title.format("")))
    feed("torrent", TORRENT_ITEMS, torrent=True)
    feed("language", [Item(token or "none", {"title": title.format(f"{token}." if token else "")}) for token in TOKENS])
    # The same guid twice in one feed, and in two.
    twice = [Item("first"), Item("second")]
    slug = stage.slug("same guid: in one feed")
    stage.feeds["same-guid"] = feed_xml("".join(item_xml(i, slug, title.format(""), stage.port) for i in twice))
    stage.indexer("same-guid")
    slug = stage.slug("same guid: in two feeds")
    for name in ("same-guid-1", "same-guid-2"):
        stage.feeds[name] = feed_xml(item_xml(twice[0], slug, title.format(""), stage.port))
        stage.indexer(name)
    for i, (case, _) in enumerate(whole_feeds("")):
        slug = stage.slug(f"feed: {case}")
        stage.feeds[f"whole-{i}"] = whole_feeds(item_xml(Item(case), slug, title.format(""), stage.port))[i][1]
        stage.indexer(f"whole-{i}")
    if app == "sonarr":
        series = row("Series", "Title = 'The Pitt'")["Id"]
        stage.vars["search"] = f"/release?episodeId={row('Episodes', 'SeriesId = ? AND SeasonNumber = 1 AND EpisodeNumber = 1', series)['Id']}"
    elif app == "radarr":
        found = stage.db.execute("SELECT m.Id FROM Movies m JOIN MovieMetadata d ON d.Id = m.MovieMetadataId WHERE d.Title = 'The Holdovers'").fetchone()
        stage.vars["search"] = f"/release?movieId={found[0]}"
    elif app == "lidarr":
        album = row("Albums", "Title = 'Always Ascending'")
        artist = row("Artists", "ArtistMetadataId = ?", album["ArtistMetadataId"])
        stage.vars["search"] = f"/release?albumId={album['Id']}&artistId={artist['Id']}"
    else:
        stage.vars["search"] = "/search?query=some+show&type=search&limit=1000"


def of_a_release(item: dict) -> dict:
    """A release without its place among the others, compared on its own; a
    guid the application made up is only that."""
    guid = item.get("guid")
    with contextlib.suppress(ValueError):
        uuid.UUID(str(guid))
        item = {**item, "guid": "<made up>"}
    if item.get("customFormats"):
        item = {**item, "customFormats": sorted(f["name"] for f in item["customFormats"])}
    return {k: v for k, v in item.items() if k not in ("releaseWeight", "indexerId", "id")}


def named(item: dict) -> str:
    """What names the case of a release: not its custom formats."""
    return " ".join(str(item.get(k)) for k in ("guid", "title", "downloadUrl", "infoUrl", "commentUrl"))


def act_releases(run: Run) -> None:
    path = run.stage.vars["search"]
    answers = run.get(path)
    run.split("search", path, clean=of_a_release, key=named, answers=answers)
    order(run, "search", path, answers)
    # An indexer that failed is set aside, and says so.
    health(run, "after the searches")
    if run.app != "prowlarr":
        answers = run.get("/release")
        run.split("RSS", "/release", clean=of_a_release, key=named, answers=answers)
        for look, label in list(run.seen):
            if look == "RSS" and all(s and s.values[0] != s.values[1] for s in (run.seen.get(("search", label)), run.seen[(look, label)])):
                # Said once.
                del run.seen[(look, label)]
        order(run, "RSS", "/release", answers)


def order(run: Run, look: str, path: str, answers: tuple) -> None:
    """Which release comes before which, among those that are the same on both
    sides: one that differs has another place for that."""
    lists = [[c for item in a.body for c in run.cases_of(named(item))] if a.status == 200 and isinstance(a.body, list) else [] for a in answers]
    same = {s.label for s in run.seen.values() if s.look == look and s.values[0] == s.values[1]}
    common = set(lists[0]) & set(lists[1]) & same
    kept = [list(dict.fromkeys(c for c in listed if c in common)) for listed in lists]
    moved = next((i for i, (a, b) in enumerate(zip(*kept)) if a != b), None)
    run.note(f"order of the {look}", "the releases both list", path, DECISION, ("the same", "the same") if moved is None else tuple(f"{moved + 1}: {k[moved]}" for k in kept))


# Checks of what the application is or is beside, not of the data.
OWN_HEALTH = {"ProxyCheck", "UpdateCheck", "MonoVersionCheck", "ServerSideNotificationService", "FpcalcCheck"}


def health(run: Run, when: str) -> None:
    """Each message of the health page, by the check that says it."""
    run.command({"name": "CheckHealth"})
    said = []
    for answer in run.get("/health"):
        checks: dict[str, list] = {}
        for x in answer.body if answer.status == 200 else []:
            # The names it lists have no order of their own.
            head, _, names = x["message"].partition(": ")
            checks.setdefault(x["source"], []).append({"type": x["type"], "message": head, "names": sorted(re.split(r", | \| ", names))})
        said.append(checks)
    for source in {**said[0], **said[1]}:
        if source not in OWN_HEALTH:
            run.note(f"health {when}", source, "/health", ANSWER, tuple(one_or_all(s.get(source)) for s in said))


# ----------------------------------------------------------- scene: formats

# Patterns by what another engine may read otherwise: `(case, pattern)`. The
# names say what .NET makes of them where it refuses.
PATTERNS = [
    ("plain", "x265"), ("in other case", "WEBRIP"), ("alternatives", "x264|x265"), ("empty alternative", "x265|"), ("lazy", "W.*?B"), ("a comment", "x(?#zz)265"), ("only spaces", "   "), ("one space", " "),
    ("lookahead", "^(?=.*1080p).*x265"), ("negative lookahead", "^(?!.*x265).*1080p"), ("lookahead at the end", "1080(?=p)"),
    ("lookbehind", "(?<=WEB[ .-])x265"), ("negative lookbehind", "(?<!WEB[ .-])x265"), ("lookbehind of any length", "(?<=WEB.*)x265"),
    ("negative lookbehind of any length", r"(?<!\bweb[ ._-]?(dl|rip)?\b.*)-(GRP)\b"), ("lookbehind of any length with a boundary", r"(?<=\bweb[ ._-]?(dl|rip)?\b.*)-(GRP)\b"),
    ("lookbehind with a group", r"(?<=(a)\1)b"),
    ("named group", r"(?<n>\d)\k<n>\k<n>"), ("named group in quotes", r"(?'n'\d)\k'n'\k'n'"), ("named group, Python's way: refused", r"(?P<n>\d)(?P=n)"), ("group named twice", r"(?<n>x)(?<n>2)\k<n>"),
    ("numbered name", r"(?<3>\d)\3\3"), ("names are counted after numbers", r"(?<n>a)(a)(b)\2"), ("back-reference", r"(\w)\1\1"), ("back-reference to nothing: refused", r"(a)\2"), ("back-reference in other case", r"(web).*\1"),
    ("back-reference to a group not reached", r"(?:(zz)|x)265\1"), ("back-reference by \\k to nothing: refused", r"\k<zz>"), ("octal", r"\x265|\170265"), ("octal after ten", r"\101"),
    ("option i", "(?i)webrip"), ("option -i", "(?-i)webrip"), ("option -i in a group", "(?-i:web)rip"), ("option x", "(?x) x 265 # zz"), ("option s", "(?s)new.line"), ("option m", "(?m)^line"), ("option n", r"(?n)(a)a"),
    ("option n with a number: refused", r"(?n)(a)\1"), ("option in the middle", "x(?-i)265.*WEB"), ("options together", "(?ix-ms) web rip"), ("option unknown: refused", "(?z)a"), ("option U: refused", "(?U)a+"),
    ("digit", r"\d{3,4}p"), ("digits alone", r"S01E01\.\d+p\."), ("digit by range", r"S01E01\.[0-9]+p\."), ("word", r"\.\w+\.1080p"), ("ASCII word", r"\.[a-z]+\.1080p"), ("boundary beside an accent", r"\bcaf\b"), ("space", r"no\sbreak"), ("no space", r"no\Sbreak"),
    ("accent in upper case", "CAF\u00c9"), ("accent in lower case", "caf\u00e9"), ("accent as a second character", "cafe\u0301"), ("sharp s", "stra\u00dfe"), ("capital sharp s", "STRA\u1e9eE"), ("two s", "strasse"),
    ("dotted capital I", "\u0130stanbul"), ("dotless i", "\u0131stanbul"), ("i", "istanbul"), ("Kelvin", "\u212aelvin"), ("k", "kelvin"), ("long s", "\u017fpecial"), ("s", "special"), ("final sigma", "\u03a3\u0391\u03a3"), ("Cyrillic", "\u043f\u0440\u0418\u0432\u0435\u0442"), ("Cherokee", "\u13a0"),
    ("possessive: refused", "a++b"), ("possessive star: refused", "a*+b"), ("atomic group", "(?>a+)b"), ("atomic group that fails", "(?>a+)ab"), ("condition on a group", "(a)?(?(1)b|x265)"), ("condition on a name", "(?<n>a)?(?(n)b|x265)"), ("condition on text", "(?(?=x)x265|WEB)"),
    ("balancing groups", r"\((?>[^()]+|(?<o>\()|(?<-o>\)))*(?(o)(?!))\)"), ("recursion: refused", "(?R)"), ("branch reset: refused", "(?|(a)|(b))"), ("verb: refused", "(*FAIL)"),
    ("Unicode class", r"\p{L}{6}\.1080p"), ("Unicode class, upper case", r"\p{Lu}{6}"), ("Unicode class, negated", r"\P{L}{4}"), ("Unicode block", r"\p{IsCyrillic}+"), ("Unicode script: refused", r"\p{Cyrillic}+"), ("Unicode class of one letter: refused", r"\pL+"), ("Unicode class, long name: refused", r"\p{Letter}"),
    ("start and end", r"\AThe.*GRP\z|\AFranz.*GRP\z"), ("\\Z", r"GRP\Z"), ("\\G", r"\GThe|\GFranz"), ("\\K: refused", r"WEB\Kx"), ("\\R: refused", r"new\Rline"), ("\\h: refused", r"\h"), ("\\X: refused", r"\X"), ("\\Q: refused", r"\Qa.b\E"), ("\\N: refused", r"\N"),
    ("end before a line break", "new$"), ("dot and a line break", "new.line"),
    ("[ in a class", "[([]dual[])]"), ("[ in a negated class", r"^[^[]+$"), ("] first in a class", "[]a]dual"), ("class alone: ]", "dual]"), ("subtraction", r"\.[a-z-[aeiou]]+\."), ("subtraction of a class", r"\.[\w-[\d]]+\.1080p"), ("&& in a class", "x[a&&b]x"), ("~~ in a class", "x[a~~b]x"), ("-- in a class", "x[+--b]x"),
    ("dash after a class", r"[\w-.]+265"), ("range to a class: refused", r"[a-\d]"), ("range backwards: refused", "[z-a]"), ("POSIX class", "[[:digit:]]+p"), ("empty class: refused", "[]"), ("empty negated class: refused", "[^]"), ("class with a boundary", r"x[\b]"),
    ("\\< and \\>", r"\<b\>"), ("escaped underscore: refused", r"under\_score"), ("escaped dash", r"\-GRP"), ("escaped slash", r"a\/b"), ("escaped space", r"no\ break"), ("escaped letter: refused", r"\y"), ("escaped letter of another alphabet: refused", "\\\u00e9"), ("backslash at the end: refused", "x265\\"),
    ("repeat with no first", "x{,3}"), ("repeat", "a{3}"), ("repeat backwards: refused", "a{3,2}"), ("repeat not closed", "x{"), ("braces alone", "{x}"), ("repeat 0", "x265a{0}"), ("star first: refused", "*a"), ("two stars: refused", "a**"), ("repeat of a repeat: refused", "a{2}{3}"), ("repeat of an anchor", "^*x265"), ("star after a lookahead", "(?=x)*265"),
    ("not closed group: refused", "(a"), ("group closed twice: refused", "a)"), ("not closed class: refused", "[a"), ("empty group", "()x265"), ("nested groups", "(" * 60 + "x265" + ")" * 60),
    ("\\x of two", r"\x78265"), ("\\u of four", r"\u0078265"), ("\\x in braces: refused", r"\x{78}265"), ("\\u in braces: refused", r"\u{78}265"), ("\\x of one: refused", r"\x7"), ("\\cJ", r"new\cJline"), ("\\e", r"\e"), ("\\0", r"\0"),
    ("an emoji", "\U0001F600"), ("an emoji in a class", "x[\U0001F600]x"), ("an emoji is two characters", "x..x"), ("an emoji is one character", r"\.x.x\."), ("half an emoji", r"\ud83d"),
    ("large repeat", ".{200,}"), ("very large repeat", "(?:a{1000}){1000}"), ("long alternation", "|".join(f"word{i}" for i in range(3000)) + "|x265"), ("start twice", "^^The|^^Franz"), ("$ in the middle", "a$b"),
]
# These stand for `{}` in the title of the application: `(case, text)`.
PAYLOADS = [
    ("x265", "WEB.x265."), ("x264", "BluRay.x264."), ("webrip", "webrip."), ("three a", "aaab."), ("three digits", "x222x."), ("Dual in brackets", "[Dual]."), ("dual in parentheses", "(dual)."), ("an accent", "caf\u00e9."), ("a capital accent", "CAF\u00c9."),
    ("an accent as a second character", "cafe\u0301."), ("sharp s", "stra\u00dfe."), ("capital sharp s", "STRA\u1e9eE."), ("two s", "STRASSE."), ("dotted capital I", "\u0130stanbul."), ("dotless i", "\u0131stanbul."), ("i", "Istanbul."), ("Kelvin sign", "\u212aelvin."), ("K", "Kelvin."),
    ("long s", "\u017fpecial."), ("sigma", "\u03c3\u03b1\u03c2."), ("Arabic digits", "\u0661\u0660\u0668\u0660p."), ("Cyrillic", "\u041f\u0440\u0438\u0432\u0435\u0442."), ("Cherokee", "\uab70."), ("an emoji", "x\U0001F600x."), ("no-break space", "no\u00a0break."), ("a line break", "new\nline."),
    ("x{,3}", "x{,3}."), ("<b>", "<b>."), ("a&&b", "xax.x&x.x-x."), ("x and three b", "xbx."), ("an underscore", "under_score."), ("a slash", "a/b."), ("nested parentheses", "(a(b)c)."), ("consonants", "bcdfg."), ("vowels", "aeiou."), ("long", "aa" * 60 + "."),
]
# A pattern that tries each way to read a run of a before it gives up on it.
SLOW = [("slow, then matches", "^(?:.*?(?=a)(?:(?=a)a|a)+c|.*end)"), ("slow, then does not", "(?:(?=a)a|a)+c")]
SLOW_PAYLOAD = ("a run of 20 a", "a" * 20 + ".end.")
LANGUAGE_IDS = [("Original", -2), ("Any", -1), ("Unknown", 0), ("English", 1), ("Italian", 5), ("Japanese", 8), ("none", 999)]
ORIGINALS = [("English", 1), ("Japanese", 8), ("Unknown", 0), ("none in the list", 999)]


def specification(kind: str, name: str = "x", negate: bool = False, **values) -> dict:
    return {"name": name, "implementation": f"{kind}Specification", "negate": negate, "required": True, "fields": [{"name": k, "value": v} for k, v in values.items()]}


def clone_item(stage: Stage, label: str, changes: dict | None = None, title: str = "Unusual {}", child: dict | None = None) -> str:
    """A series, a movie or an artist of its own for one case, with what
    hangs from it: three episodes, or an album of four tracks. `changes` go
    to it (and, in Radarr and Lidarr, to its metadata where the column is
    there), `child` to the episodes or to the album."""
    slug, changes, child = stage.slug(label), dict(changes or {}), child or {}
    title, number = title.replace("{}", slug), 900000 + len(stage.labels)
    clean = re.sub(r"[^a-z0-9]", "", title.lower())
    if stage.app == "sonarr":
        base = stage.row("Series", "Title = 'The Pitt'")
        seasons = [{"seasonNumber": 1, "monitored": True, "images": []}]
        new = stage.add("Series", base, **{"TvdbId": number, "TvRageId": 0, "TvMazeId": 0, "TmdbId": 0, "ImdbId": None, "Title": title, "TitleSlug": slug, "CleanTitle": clean, "SortTitle": title.lower(), "Images": [], "Actors": [],
                                           "Path": f"/tv/{title}", "Seasons": seasons, "Tags": [], "Monitored": 1, "QualityProfileId": 1, "UseSceneNumbering": 0, **changes})
        base = stage.row("Episodes", "SeriesId = ? AND SeasonNumber = 1", base["Id"])
        for n in (1, 2, 3):
            stage.ids[f"{slug}-{n}"] = stage.add("Episodes", base, **{"SeriesId": new, "EpisodeNumber": n, "AbsoluteEpisodeNumber": None, "Title": f"Part {n}", "EpisodeFileId": 0, "TvdbId": number * 10 + n, "Images": [],
                                                                      "Monitored": 1, "LastSearchTime": None, **child})
    elif stage.app == "radarr":
        base = stage.row("Movies")
        metadata = stage.row("MovieMetadata", "Id = ?", base["MovieMetadataId"])
        meta = stage.add("MovieMetadata", metadata, **{"TmdbId": number, "ImdbId": None, "Title": title, "SortTitle": title.lower(), "CleanTitle": clean, "OriginalTitle": title, "CleanOriginalTitle": clean, "Year": 2021, "Images": [],
                                                       "Recommendations": [], "CollectionTmdbId": 0, "CollectionTitle": None, **child, **{k: v for k, v in changes.items() if k in metadata}})
        new = stage.add("Movies", base, **{"Path": f"/movies/{title}", "Tags": [], "MovieFileId": 0, "MovieMetadataId": meta, "QualityProfileId": 1, "LastSearchTime": None, "Monitored": 1, **{k: v for k, v in changes.items() if k in base}})
    else:
        base = stage.row("Artists")
        metadata = stage.row("ArtistMetadata", "Id = ?", base["ArtistMetadataId"])
        meta = stage.add("ArtistMetadata", metadata, **{"ForeignArtistId": mbid(number, 1), "Name": title, "Images": [], "Links": [], **{k: v for k, v in changes.items() if k in metadata}})
        new = stage.add("Artists", base, **{"CleanName": clean, "SortName": title.lower(), "Path": f"/music/{title}", "Tags": [], "ArtistMetadataId": meta, "Monitored": 1, **{k: v for k, v in changes.items() if k in base}})
        album = stage.add("Albums", stage.row("Albums"), **{"ForeignAlbumId": mbid(number, 2), "Title": f"Record {slug}", "CleanTitle": f"record{slug}", "ArtistMetadataId": meta, "ReleaseDate": "2018-06-01 00:00:00Z", "Images": [], "Links": [], "Monitored": 1, "AddOptions": None, **child})
        release = stage.add("AlbumReleases", stage.row("AlbumReleases"), ForeignReleaseId=mbid(number, 3), AlbumId=album, Title=f"Record {slug}", TrackCount=4, Monitored=1, Duration=24000)
        base = stage.row("Tracks", "MediumNumber = 1")
        for n in (1, 2, 3, 4):
            stage.ids[f"{slug}-{n}"] = stage.add("Tracks", base, ForeignTrackId=mbid(number, 10 + n), ForeignRecordingId=mbid(number, 20 + n), Title=f"Part {n}", TrackFileId=0, Duration=6000, AbsoluteTrackNumber=n, TrackNumber=str(n),
                                                 AlbumReleaseId=release, ArtistMetadataId=meta)
        stage.ids[f"{slug}-album"] = album
    stage.ids[slug] = new
    return slug


def mbid(number: int, kind: int) -> str:
    return str(uuid.UUID(int=(0xCA5E << 112) | (4 << 76) | (8 << 60) | (kind << 32) | number))


def release_title(app: str, title: str, rest: str = "") -> str:
    """A release of the first episode, the movie or the album of a clone."""
    dotted = title.replace(" ", ".")
    slug = title.split()[-1]
    return {"sonarr": f"{dotted}.S01E01.{rest}1080p.WEB-DL.DDP5.1.H.264-GRP", "radarr": f"{dotted}.2021.{rest}1080p.WEB-DL.DDP5.1.H.264-GRP"}.get(app, f"{dotted}-Record.{slug}-{rest}WEB-FLAC-2018-GRP")


def plant_formats(stage: Stage) -> None:
    template = stage.row("Indexers", "Implementation = 'Newznab'")
    plant_nothing_else(stage)
    row = stage.row
    stage.row = lambda table, where="1", *args: template if table == "Indexers" else row(table, where, *args)
    stage.vars["originals"] = {}
    if stage.app in ("sonarr", "radarr"):
        for name, language in ORIGINALS:
            stage.vars["originals"][name] = clone_item(stage, f"original language {name}", {"OriginalLanguage": language})
    if stage.app == "radarr":
        items = ""
        for wanted, language in LANGUAGE_IDS:
            profile = stage.add("QualityProfiles", row("QualityProfiles", "Name = 'Any'"), Name=f"wants {wanted}", Language=language)
            for name, original in ORIGINALS[:3]:
                movie = clone_item(stage, f"profile wants {wanted}, original {name}", {"QualityProfileId": profile, "OriginalLanguage": original}, "Unusual Film {}")
                for token in ("", "iTA", "ITA.ENG", "JAPANESE", "MULTi", "VOSTFR", "Dual.Audio"):
                    slug = stage.slug(f"profile wants {wanted}, original {name}, release {token or 'of none'}")
                    items += item_xml(Item(""), slug, release_title("radarr", f"Unusual Film {movie}", f"{token}." if token else ""), stage.port)
        stage.feeds["profiles"] = feed_xml(items)
        stage.indexer("profiles")


def act_formats(run: Run) -> None:
    title = TITLES[run.app]
    formats: dict[str, str] = {}

    def create(label: str, specifications: list[dict]) -> None:
        slug = run.stage.slug(label)
        answers = run.send("POST", "/customformat", {"name": slug, "includeCustomFormatWhenRenaming": False, "specifications": specifications})
        run.note("custom format saved", label, "/customformat", DECISION, tuple("saved" if a.status == 201 else f"refused with {a.status}" for a in answers))
        if all(a.status == 201 for a in answers):
            formats[slug] = label
            return
        for i, a in enumerate(answers):
            # One that only one side has would mark each release.
            if a.status == 201:
                run.pair.one(i, "DELETE", f"{run.api}/customformat/{a.body['id']}")

    def matches(look: str, titles: list[tuple[str, str]]) -> None:
        """Which formats each title has, turned into which titles each format has."""
        found: dict[str, tuple[dict, dict]] = {label: ({}, {}) for label in formats.values()}
        for name, text in titles:
            answers = run.get(f"/parse?title={urllib.parse.quote(text, safe='')}")
            bodies = [a.body if a.status == 200 and isinstance(a.body, dict) else {} for a in answers]
            kept = tuple({k: v for k, v in b.items() if k in ("languages", "parsedEpisodeInfo", "parsedMovieInfo", "parsedAlbumInfo")} for b in bodies)
            run.note(f"{look}: title read", name, "/parse", DECISION, tuple(k if a.status == 200 else unusual.said(a) for k, a in zip(kept, answers)))
            if any(a.status != 200 for a in answers):
                continue
            has = [{f["name"] for f in b.get("customFormats") or []} for b in bodies]
            for i, names in enumerate(has):
                for slug, label in formats.items():
                    found[label][i][name] = slug in names
        for label, sides in found.items():
            run.note(look, label, "/parse", DECISION, tuple(sorted(n for n, yes in s.items() if yes) for s in sides))

    for label, pattern in PATTERNS:
        create(f"pattern: {label}", [specification("ReleaseTitle", value=pattern)])
    create("pattern negated", [specification("ReleaseTitle", negate=True, value="x265")])
    create("pattern empty", [specification("ReleaseTitle", value="")])
    create("pattern missing", [specification("ReleaseTitle")])
    matches("format matches", [(name, title.format(text)) for name, text in PAYLOADS])
    if run.app in ("sonarr", "radarr"):
        formats.clear()
        for name, language in LANGUAGE_IDS:
            for excepted in (False, True):
                for negate in (False, True):
                    create(f"language {name}{', except' if excepted else ''}{', negated' if negate else ''}", [specification("Language", negate=negate, value=language, exceptLanguage=excepted)])
        titles = [(f"original {name}, {token or 'no language'}", release_title(run.app, f"Unusual {slug}", f"{token}." if token else ""))
                  for name, slug in run.stage.vars["originals"].items() for token in ("", "iTA", "ITA.ENG", "JAPANESE", "MULTi", "VOSTFR", "Dual.Audio", "Original")]
        matches("language format matches", titles)
    if run.app == "radarr":
        run.split("RSS", "/release", clean=of_a_release, key=named)
    formats.clear()
    for label, pattern in SLOW:
        create(f"pattern: {label}", [specification("ReleaseTitle", value=pattern)])
    matches("slow format matches", [(SLOW_PAYLOAD[0], title.format(SLOW_PAYLOAD[1]))])


# ----------------------------------------------- scenes: library and files

CLIPS = REPO / "tests/fixtures/media"
WEB_1080 = 3
NFC, NFD = "Caf\u00e9", "Cafe\u0301"
KINDS = {"sonarr": ("series", "episodefile", "seriesId"), "radarr": ("movie", "moviefile", "movieId"), "lidarr": ("artist", "trackfile", "artistId")}


def id3(title: str, album: str, artist: str, track: int, **ids: str) -> bytes:
    """An ID3v2.4 tag: what Lidarr needs to know a file of a clone."""
    def frame(name: str, data: bytes) -> bytes:
        return name.encode() + synchsafe(len(data)) + b"\0\0" + data

    def synchsafe(n: int) -> bytes:
        return bytes((n >> s) & 0x7F for s in (21, 14, 7, 0))

    texts = {"TIT2": title, "TALB": album, "TPE1": artist, "TPE2": artist, "TRCK": f"{track}/4", "TPOS": "1/1", "TDRC": "2018"}
    frames = b"".join(frame(k, b"\3" + v.encode()) for k, v in texts.items())
    frames += b"".join(frame("TXXX", b"\3" + f"MusicBrainz {k} Id".encode() + b"\0" + v.encode()) for k, v in ids.items())
    return b"ID3\4\0\0" + synchsafe(len(frames)) + frames


class Home:
    """One item with a place on the disk. Its files are named from its folder
    (`Season 01/…`), or from the root when the name starts with a slash."""

    def __init__(self, stage: Stage, label: str, path: str | None = None, title: str = "Unusual {}", changes: dict | None = None, child: dict | None = None):
        self.stage, self.app = stage, stage.app
        slug = f"case{len(stage.labels) + 1:03d}x"
        changes = dict(changes or {})
        if path is not None:
            changes["Path"] = path.format(slug)
        self.slug = clone_item(stage, label, changes, title, child)
        self.id, self.title = stage.ids[slug], title.replace("{}", slug)
        self.path = changes.get("Path", f"{ROOT[self.app]}/{self.title}")
        # Where the usual files go, and a folder within the item's.
        self.sub = {"sonarr": "Season 01/", "radarr": "Part/", "lidarr": f"Record {slug} (2018)/"}[self.app]
        self.usual = "" if self.app == "radarr" else self.sub
        self.ext = "mp3" if self.app == "lidarr" else "mkv"
        self.first, self.second = self.usual + self.name(1), self.usual + self.name(2)
        self.away = f"/downloads/away/{slug}"

    def name(self, n: int = 1, ext: str | None = None, quality: str | None = None) -> str:
        """The name the format gives the file of the n-th episode or track; a
        movie has one, so there the second is another quality."""
        ext = ext or self.ext
        if self.app == "sonarr":
            return f"{self.title} - S01E{n:02d} - Part {n} {quality or 'WEBDL-1080p'}.{ext}"
        if self.app == "radarr":
            return f"{self.title} (2021) {quality or ('WEBDL-1080p' if n == 1 else 'HDTV-720p')}.{ext}"
        return f"{self.title} - Record {self.slug} - {n:02d} - Part {n}.{ext}"

    def clip(self, n: int = 1) -> bytes | Path:
        if self.app != "lidarr":
            return CLIPS / "episode.mkv"
        number = 900000 + int(self.slug[4:7])
        tag = id3(f"Part {n}", f"Record {self.slug}", self.title, n, Artist=mbid(number, 1), Album=mbid(number, 3), **{"Album Artist": mbid(number, 1), "Release Group": mbid(number, 2), "Release Track": mbid(number, 10 + n)})
        return tag + (REPO / f"tests/fixtures/music/untagged/track{min(n, 4):02d}.mp3").read_bytes()

    def at(self, name: str) -> str:
        return name if name.startswith("/") else f"{self.path}/{name}"

    def file(self, name: str | None = None, data: bytes | None = None, n: int = 1) -> "Home":
        self.stage.disk.append(("file", self.at(name or self.first), self.clip(n) if data is None else data))
        return self

    def link(self, name: str, target: str) -> "Home":
        self.stage.disk.append(("link", self.at(name).rstrip("/"), target))
        return self

    def folder(self, name: str = "") -> "Home":
        self.stage.disk.append(("dir", self.at(name)))
        return self

    def mode(self, name: str, mode: int) -> "Home":
        self.stage.disk.append(("mode", self.at(name), mode))
        return self

    def old(self, name: str) -> "Home":
        """Gives a file a date of long ago."""
        self.stage.disk.append(("time", self.at(name), LONG_AGO))
        return self

    def known(self, name: str | None = None, n: int = 1, **changes) -> "Home":
        """A row for a file, which the n-th episode or track, or the movie, has."""
        stage, name = self.stage, self.first if name is None else name
        quality = {"quality": {"lidarr": 1}.get(self.app, WEB_1080), "revision": {"version": 1, "real": 0, "isRepack": False}}
        clip = self.clip(n)
        row = {"Size": len(clip) if isinstance(clip, bytes) else clip.stat().st_size, "DateAdded": "2026-01-01 00:00:00Z", "SceneName": None, "ReleaseGroup": "GRP", "MediaInfo": None, "OriginalFilePath": None, "Quality": quality, "IndexerFlags": 0}
        if self.app == "sonarr":
            new = stage.add("EpisodeFiles", stage.row("EpisodeFiles"), **{**row, "SeriesId": self.id, "SeasonNumber": 1, "RelativePath": name, "Languages": [1], "ReleaseType": 1, "ReleaseHash": "", **changes})
            stage.db.execute("UPDATE Episodes SET EpisodeFileId = ? WHERE Id = ?", (new, stage.ids[f"{self.slug}-{n}"]))
        elif self.app == "radarr":
            new = stage.add("MovieFiles", stage.row("MovieFiles"), **{**row, "MovieId": self.id, "RelativePath": name, "Languages": [1], "Edition": "", **changes})
            stage.db.execute("UPDATE Movies SET MovieFileId = ? WHERE Id = ?", (new, self.id))
        else:
            new = stage.add("TrackFiles", stage.row("TrackFiles"), **{**row, "AlbumId": stage.ids[f"{self.slug}-album"], "Path": self.at(name), "Modified": "2026-01-01 00:00:00Z", **changes})
            stage.db.execute("UPDATE Tracks SET TrackFileId = ? WHERE Id = ?", (new, stage.ids[f"{self.slug}-{n}"]))
        stage.ids[f"{self.slug}-file{n}"] = new
        return self


def root_folder(stage: Stage, path: str) -> None:
    stage.add("RootFolders", stage.row("RootFolders"), Path=path, **({"Name": path} if stage.app == "lidarr" else {}))


def only_clones(stage: Stage) -> None:
    """The library of the fixture goes: none of its files is on the disk.
    One item stays, since the clones are made from it."""
    plant_nothing_else(stage)
    keep = {"sonarr": [("Series", "Title = 'The Pitt'")], "radarr": [("Movies", "1")], "lidarr": [("Artists", "1")]}[stage.app][0]
    kept = stage.row(*keep)["Id"]
    for table in ("History", "Blocklist", "PendingReleases"):
        stage.db.execute(f"DELETE FROM {table}")
    rows = {t: stage.row(t) for t in ({"sonarr": ["EpisodeFiles"], "radarr": ["MovieFiles"], "lidarr": ["TrackFiles"]}[stage.app])}
    if stage.app == "sonarr":
        stage.db.execute("DELETE FROM Series WHERE Id <> ?", (kept,))
        stage.db.execute("DELETE FROM Episodes WHERE SeriesId <> ?", (kept,))
        stage.db.execute("UPDATE Episodes SET EpisodeFileId = 0")
    elif stage.app == "radarr":
        stage.db.execute("DELETE FROM Movies WHERE Id <> ?", (kept,))
        stage.db.execute("UPDATE Movies SET MovieFileId = 0")
    else:
        meta = stage.row("Artists", "Id = ?", kept)["ArtistMetadataId"]
        stage.vars["album"] = stage.row("Albums", "ArtistMetadataId = ?", meta)
        stage.db.execute("DELETE FROM Artists WHERE Id <> ?", (kept,))
        stage.db.execute("DELETE FROM Albums WHERE ArtistMetadataId <> ?", (meta,))
        stage.db.execute("UPDATE Tracks SET TrackFileId = 0")
        stage.config("allowfingerprinting", "Never")
        # It would scan what is put there on its own, at a time of its own.
        stage.config("watchlibraryforchanges", "False")
    for table in rows:
        stage.db.execute(f"DELETE FROM {table}")
    stage.templates.update(rows)


MEDIA_LANGUAGES = ["eng", "kan", "yue", "fil", "tgl", "mol", "und", "ger", "deu", "fre", "chi", "zho", "cmn", "nob", "nor", "por", "pob", "scr", "hrv", "zxx", "mis", "mul", "qaa", "zzz", "en", "ENG", "", "english", "amh", "ton", "div", "gsw", "heb", "iw", "rum", "ron", "per", "fas", "srp", "kaz"]
MEDIA_CODECS = [("xvid", "mpeg4", "xvid"), ("XviD", "mpeg4", "XVID"), ("DivX", "mpeg4", "DX50"), ("DivX 3", "msmpeg4v3", "DIV3"), ("mpeg4 of no name", "mpeg4", ""), ("mpeg4 mp4v", "mpeg4", "mp4v"), ("h264", "h264", "avc1"), ("hevc", "hevc", "hev1"),
                ("av1", "av1", "av01"), ("vc1", "vc1", "WVC1"), ("vp9", "vp9", "vp09"), ("mpeg2", "mpeg2video", "mpg2"), ("wmv3", "wmv3", "WMV3"), ("unknown", "zz", "zzzz"), ("none", None, None)]
MEDIA_AUDIO = [("aac", "aac", "LC"), ("aac HE", "aac", "HE-AACv2"), ("dts", "dts", "DTS"), ("dts HD MA", "dts", "DTS-HD MA"), ("dts X", "dts", "DTS-HD MA + DTS:X"), ("truehd", "truehd", ""), ("truehd Atmos", "truehd", "Dolby TrueHD + Dolby Atmos"),
               ("eac3 Atmos", "eac3", "Dolby Digital Plus + Dolby Atmos"), ("opus", "opus", ""), ("flac", "flac", ""), ("mp3", "mp3", ""), ("pcm", "pcm_s16le", ""), ("unknown", "zz", ""), ("none", None, None)]


def plant_library(stage: Stage) -> None:
    app = stage.app
    only_clones(stage)
    homes: list[tuple[Home, bool]] = []  # and whether it is scanned again

    def home(label: str, *args, scan: bool = True, **kwargs) -> Home:
        homes.append((Home(stage, label, *args, **kwargs), scan))
        return homes[-1][0]

    many = app != "radarr"
    h = home("as usual").file()
    if many:
        h.file(h.second, n=2)
    home("as usual, in the library").file().known()
    # -- what is not there
    home("folder missing").known()
    home("folder missing, no file known")
    home("folder empty").folder().known()
    h = home("folder without the file").file("notes.txt", b"zz").known()
    h = home("inner folder empty").folder("Empty/Empty").known()
    if many:
        h = home("one of two files gone").file().known(n=1)
        h.known(h.second, n=2)
    for state in ("missing", "empty", "unreadable", "a broken link"):
        root = f"/downloads/roots/{state.replace(' ', '-')}"
        root_folder(stage, root)
        home(f"root folder {state}", root + "/Unusual {}").known()
        if state == "empty":
            stage.disk.append(("dir", root))
        elif state == "unreadable":
            stage.disk += [("dir", root), ("mode", root, 0)]
        elif state == "a broken link":
            stage.disk.append(("link", root, "/downloads/nowhere"))
    root_folder(stage, "/downloads/roots/link")
    stage.disk += [("dir", "/downloads/roots/real"), ("link", "/downloads/roots/link", "/downloads/roots/real")]
    h = home("root folder a link", "/downloads/roots/link/Unusual {}").known()
    h.file(f"/downloads/roots/real/Unusual {h.slug}/{h.first}")
    home("outside of every root folder", "/downloads/lost/Unusual {}").file().known()
    # -- closed to it
    for what, mode in (("unreadable", 0), ("without the right to enter", 0o644), ("without the right to list", 0o311)):
        home(f"folder {what}").file().known().mode("", mode)
        if many or mode == 0:
            h = home(f"inner folder {what}")
            h.file(h.sub + h.name(1)).known(h.sub + h.name(1)).mode(h.sub, mode)
    h = home("another inner folder unreadable").file().known()
    h.folder("Closed").mode("Closed", 0)
    home("file unreadable").file().mode(home_first(homes), 0)
    home("file unreadable, in the library").file().known().mode(home_first(homes), 0)
    # -- links
    for known in (False, True):
        more = ", in the library" if known else ""
        h = home(f"inner folder a link{more}")
        name = h.sub + h.name(1)
        h.file(f"{h.away}/{h.name(1)}").link(h.sub, h.away)
        cases = [(h, name)]
        h = home(f"folder a link{more}")
        h.file(f"{h.away}/{h.first}").link("", h.away)
        cases.append((h, h.first))
        h = home(f"file a link{more}")
        h.file(f"{h.away}/real.{h.ext}").link(h.first, f"{h.away}/real.{h.ext}")
        cases.append((h, h.first))
        h = home(f"file a relative link{more}")
        h.file(f"real.{h.ext}.bak").link(h.first, ("../" if many else "") + f"real.{h.ext}.bak")
        cases.append((h, h.first))
        h = home(f"file a link of a link{more}")
        h.file(f"{h.away}/real.{h.ext}").link(f"{h.away}/link.{h.ext}", f"{h.away}/real.{h.ext}").link(h.first, f"{h.away}/link.{h.ext}")
        cases.append((h, h.first))
        h = home(f"file a broken link{more}")
        h.link(h.first, "/downloads/nowhere/real.mkv")
        cases.append((h, h.first))
        h = home(f"inner folder a broken link{more}")
        h.folder().link(h.sub, "/downloads/nowhere")
        cases.append((h, h.sub + h.name(1)))
        h = home(f"file a link to itself{more}")
        h.link(h.first, h.at(h.first))
        cases.append((h, h.first))
        h = home(f"folder a link to itself{more}")
        h.link("", h.path)
        cases.append((h, h.first))
        if known:
            for h, name in cases:
                h.known(name)
    h = home("a link to its own folder within it").file().known()
    h.link("Loop", h.path)
    h = home("a link to the parent within it").file().known()
    h.link(h.sub + "Up" if many else "Up", "..")
    h = home("a link to the root folder within it").file().known()
    h.link("All", "/downloads/roots/real")
    h = home("two links to one folder").file().known()
    h.file(f"{h.away}/{h.name(2)}", n=2).link("One", h.away).link("Two", h.away)
    h = home("two names of one file")
    h.file().known().link(h.second, h.at(h.first))
    # -- two files for one
    other = "HDTV-720p"
    for case, known in (("new", 0), ("one in the library", 1), ("the worse in the library", 2)):
        h = home(f"two files for one: {case}")
        better, worse = h.usual + h.name(1), h.usual + (h.name(1, quality=other) if app != "lidarr" else h.name(1, ext="MP3").replace("Part 1", "Part 1 again"))
        h.file(better).file(worse)
        if known:
            h.known(better if known == 1 else worse)
    if app != "lidarr":
        h = home("two files for one: another ending").file()
        h.file(h.usual + h.name(1, "mp4"))
        h = home("two files for one: in two folders").file()
        h.file(f"Other/{h.name(1)}")
    h = home("the known file is in another place").known()
    h.file(f"Other/{h.name(1)}")
    h = home("the known file has another size").file().known(Size=5)
    h = home("the known file is outside of the folder", scan=True)
    h.file(f"{h.away}/{h.name(1)}").known(f"../../downloads/away/{h.slug}/{h.name(1)}")
    # -- names
    for case, disk, known in (("NFC", NFC, None), ("NFD", NFD, None), ("NFC, in the library", NFC, NFC), ("NFD, in the library", NFD, NFD), ("NFD, in the library as NFC", NFD, NFC), ("NFC, in the library as NFD", NFC, NFD)):
        h = home(f"accents: name {case}")
        name = h.usual + h.name(1).replace(f".{h.ext}", " {}." + h.ext)
        h.file(name.format(disk))
        if known:
            h.known(name.format(known))
    h = home("accents: both forms").file()
    for form in (NFC, NFD):
        h.file(h.usual + h.name(1).replace(f".{h.ext}", f" {form}.{h.ext}"))
    h = home("accents: folder NFD on the disk, NFC in the library", ROOT[app] + "/" + NFC + " {}").known()
    h.file(f"{ROOT[app]}/{NFD} {h.slug}/{h.first}")
    for case, text in (("255 bytes", "x"), ("255 bytes of two each", "\u00e9")):
        h = home(f"name of {case}")
        tail = " " + h.name(1)
        room = 255 - len(tail.encode())
        text = "[" + text * ((room - 2) // len(text.encode()))+ "]"
        h.file(h.usual + text + tail)
    h = home("path of 700 characters")
    h.file("/".join(["y" * 200] * 3) + "/" + h.name(1))
    ODD = [("a quote", 'a"b'), ("a backslash", "a\\b"), ("a line break", "a\nb"), ("a tab", "a\tb"), ("a colon", "a: b"), ("a question mark", "a? b"), ("a percent code", "a%20b"), ("a plus", "a+b"), ("a hash", "a#b"), ("an emoji", "a\U0001F600b"),
           ("bytes that are no text", "a\udcff\udcfeb"), ("two spaces", "a  b"), ("a no-break space", "a\u00a0b"), ("a zero-width space", "a\u200bb"), ("a control character", "a\x01b"), ("braces", "a {b}"), ("Cyrillic", "\u041f\u0440\u0438\u0432\u0435\u0442"), ("Arabic", "\u0645\u0631\u062d\u0628\u0627")]
    for case, text in ODD:
        h = home(f"file name with {case}")
        h.file(h.usual + h.name(1).replace(f".{h.ext}", f" {text}.{h.ext}"))
    for case, folder in (("a space at the end", "Extra disc "), ("a dot at the end", "Extra disc."), ("a space at the start", " Extra disc"), ("a backslash", "Extra\\disc"), ("a line break", "Extra\ndisc"), ("bytes that are no text", "Extra\udcff")):
        h = home(f"inner folder name with {case}")
        h.file(f"{folder}/{h.name(1)}")
    for case, path in (("a space at the end", "{}Unusual {{}} "), ("a dot at the end", "{}Unusual {{}}."), ("a slash at the end", "{}Unusual {{}}/"), ("two slashes", "{}/Unusual {{}}"), ("a dot step", "{}./Unusual {{}}"), ("a step up", "{}x/../Unusual {{}}"), ("a backslash", "{}Unusual\\{{}}")):
        h = home(f"path of the item with {case}", path.format(ROOT[app] + "/"))
        h.file(f"{os.path.normpath(h.path)}/{h.first}").known()
    h = home("path of the item a file", ROOT[app] + "/Unusual {}")
    h.known().stage.disk.append(("file", h.path, b"zz"))
    h = home("two items with one folder", ROOT[app] + "/shared").file()
    h = home("two items with one folder, the other", ROOT[app] + "/shared").file()
    h = home("item within the folder of another").file()
    h = home("item within the folder of another, the other", h.path + "/Unusual {}").file().known()
    # -- upper and lower case
    h = home("folder in another case").known()
    h.file(f"{ROOT[app]}/UNUSUAL {h.slug}/{h.first}")
    h = home("file in another case").known()
    h.file(h.first.replace("Part", "PART"))
    h = home("two folders that differ in case").file().known()
    h.file(f"{h.sub.upper() if h.app != 'lidarr' else h.sub.replace('Record', 'RECORD')}{h.name(2)}", n=2)
    h = home("ending in capitals")
    h.file(h.usual + h.name(1, h.ext.upper()))
    # -- what is no video, or not one to take
    if app != "lidarr":
        for ext in ("mp4", "avi", "webm", "ts", "m2ts", "iso", "img", "strm", "mkv.part", "mkv.!qB", "wmv", "ogm", "rmvb", "vob", "mk3d", "divx", "zz", "srt", "exe"):
            h = home(f"ending .{ext}")
            h.file(h.usual + h.name(1, ext))
        h = home("ending .mk3d, in the library")
        h.file(h.usual + h.name(1, "mk3d")).known()
        h = home("no ending")
        h.file(h.usual + h.name(1)[:-4])
    else:
        for ext in ("flac", "m4a", "wma", "wv"):
            h = home(f"music in .{ext}")
            h.file(h.usual + h.name(1, ext), (REPO / f"tests/fixtures/music/formats/01.{ext}").read_bytes())
        for ext in ("ogg", "opus", "ape", "aif", "m4b", "mp3.part", "zz", "cue"):
            h = home(f"ending .{ext}")
            h.file(h.usual + h.name(1, ext))
        h = home("tags missing")
        h.file(data=(REPO / "tests/fixtures/music/untagged/track01.mp3").read_bytes())
        h = home("the four tracks")
        for n in (1, 2, 3, 4):
            h.file(h.usual + h.name(n), n=n)
        h = home("the four tracks, untagged")
        for n in (1, 2, 3, 4):
            h.file(h.usual + h.name(n), (REPO / f"tests/fixtures/music/untagged/track{n:02d}.mp3").read_bytes())
        h = home("more tracks than the album")
        for n in (1, 2, 3, 4, 5, 6):
            h.file(h.usual + h.name(n), n=n)
    for known in (False, True):
        h = home("0 bytes" + (", in the library" if known else "")).file(data=b"")
        h = home("no video in it" + (", in the library" if known else "")).file(data=b"zz" * 5000)
        if known:
            homes[-1][0].known()
            homes[-2][0].known()
    for folder in ("Sample", "sample", "Samples", "Extras", "extras", "Featurettes", "Trailers", "Behind The Scenes", "Deleted Scenes", "Interviews", "Scenes", "Shorts", "Other", "Specials", ".hidden", "@eaDir", ".@__thumb", ".AppleDouble", "#recycle", "$RECYCLE.BIN", "lost+found", "Subs", "Backdrops", "Theme-Music", "Plex Versions", "BDMV/STREAM", "VIDEO_TS"):
        h = home(f"in the folder {folder}")
        h.file(f"{folder}/{h.name(1)}")
    h = home("in the inner folder's Extras")
    h.file(f"{h.sub}Extras/{h.name(1)}")
    for case, change in (("hidden", lambda n: "." + n), ("starting with ._", lambda n: "._" + n), ("with -trailer", lambda n: n[:-4] + "-trailer" + n[-4:]), ("with -sample", lambda n: n[:-4] + "-sample" + n[-4:]), ("sample alone", lambda n: "sample" + n[-4:]),
                         ("with -featurette", lambda n: n[:-4] + "-featurette" + n[-4:]), ("with -behindthescenes", lambda n: n[:-4] + "-behindthescenes" + n[-4:]), ("with -other", lambda n: n[:-4] + "-other" + n[-4:]), ("starting with ~", lambda n: "~" + n)):
        h = home(f"file {case}").file()
        h.file(h.usual + change(h.name(2)), n=2)
    h = home("folder named as a file").folder(h.usual + "zz.mkv").file()
    h.folder(h.usual + h.name(2))
    h = home("subtitles and the like beside").file().known()
    for ext in ("srt", "en.srt", "en.forced.srt", "it.sdh.ass", "nfo", "jpg", "txt"):
        h.file(h.first[:-4] + "." + ext, b"zz")
    h = home("subtitles of no video").folder()
    h.file(h.first[:-4] + ".srt", b"zz")
    # -- which item, which episode
    if app == "sonarr":
        for case, name in (("two episodes", "S01E01-E02"), ("three episodes", "S01E01E02E03"), ("episode that does not exist", "S01E99"), ("season that does not exist", "S09E01"), ("special", "S00E01"), ("one that exists and one that does not", "S01E03E99"), ("1x01", "1x01"), ("episode alone", "E01"), ("number alone", "101"),
                           ("date", "2025-01-09"), ("absolute", "001"), ("season pack", "S01"), ("Season 1 Episode 1", "Season 1 Episode 1"), ("words", "zz"), ("episode 0", "S01E00"), ("range backwards", "S01E03-E01")):
            h = home(f"named by {case}")
            h.file(f"Season 01/{h.title} - {name} WEBDL-1080p.mkv")
        h = home("named by the episode alone")
        h.file("Season 01/S01E01.mkv")
        h = home("named by a number alone")
        h.file("Season 01/01.mkv")
        h = home("in the folder of another season")
        h.file(f"Season 02/{h.name(1)}")
        h = home("in the root of the series")
        h.file(h.name(1))
        h = home("name of another series")
        h.file("Season 01/Another Show - S01E01 WEBDL-1080p.mkv")
        h = home("two episodes, one file in the library").file("Season 01/both S01E01E02.mkv").known("Season 01/both S01E01E02.mkv", 1)
        stage.db.execute("UPDATE Episodes SET EpisodeFileId = ? WHERE Id = ?", (stage.ids[f"{h.slug}-file1"], stage.ids[f"{h.slug}-2"]))
    elif app == "radarr":
        for case, name in (("another movie", "Another Film (1999) WEBDL-1080p.mkv"), ("another year", "Unusual {} (1999) WEBDL-1080p.mkv"), ("words", "zz.mkv"), ("a number", "1.mkv"), ("an edition", "Unusual {} (2021) {{edition-Director's Cut}} WEBDL-1080p.mkv"), ("an episode", "Unusual {} S01E01.mkv")):
            h = home(f"named by {case}")
            h.file(name.format(h.slug))
        h = home("in two parts")
        for n in (1, 2):
            h.file(f"{h.title} (2021) cd{n} WEBDL-1080p.mkv")
        h = home("folder that is the root of others").file()
    # -- what the media says of itself, for the names
    base = {"schemaRevision": 14, "containerFormat": "matroska", "videoFormat": "h264", "videoCodecID": "avc1", "videoProfile": "High", "videoBitrate": 0, "videoBitDepth": 8, "videoHdrFormat": "none", "height": 1080, "width": 1920, "audioFormat": "ac3", "audioProfile": "",
            "audioBitrate": 384000, "runTime": "00:29:03.8720000", "audioStreamCount": 1, "audioChannels": 6, "audioChannelPositions": "5.1", "videoFps": 25.0, "audioLanguages": ["eng"], "subtitles": ["eng"], "scanType": "Progressive"}
    if app != "lidarr":
        table, column = ("StandardEpisodeFormat", "{Series Title} - S{season:00}E{episode:00}") if app == "sonarr" else ("StandardMovieFormat", "{Movie Title} ({Release Year})")
        stage.db.execute(f"UPDATE NamingConfig SET {table} = ?", (column + " {Quality Full} {MediaInfo VideoCodec} {MediaInfo AudioCodec} {MediaInfo AudioChannels} {MediaInfo AudioLanguagesAll} {MediaInfo SubtitleLanguagesAll} {MediaInfo VideoBitDepth} {MediaInfo VideoDynamicRangeType}",))
        media = [(f"audio in {x or 'no language'}", {"audioLanguages": [x], "subtitles": [x]}) for x in MEDIA_LANGUAGES]
        media += [(f"video {case}", {"videoFormat": f, "videoCodecID": c}) for case, f, c in MEDIA_CODECS] + [(f"audio {case}", {"audioFormat": f, "audioProfile": c}) for case, f, c in MEDIA_AUDIO]
        media += [(f"channels {c}, {p}", {"audioChannels": c, "audioChannelPositions": p}) for c, p in ((0, None), (0, ""), (2, "stereo"), (1, "mono"), (8, "7.1"), (6, "5.1(side)"), (6, "zz"), (3, "2.1"), (16, None), (2, "downmix"))]
        media += [("languages several, repeated", {"audioLanguages": ["eng", "eng", "ita", "und"], "subtitles": ["ita", "eng", "eng"]}), ("languages none", {"audioLanguages": [], "subtitles": []}), ("languages missing", {"audioLanguages": None, "subtitles": None})]
        media += [(f"range {x}", {"videoHdrFormat": x, "videoBitDepth": 10}) for x in ("pq10", "hdr10", "hdr10Plus", "hlg10", "dolbyVision", "dolbyVisionHdr10", "dolbyVisionHdr10Plus", "dolbyVisionHlg", "dolbyVisionSdr", "unknown")]
        for case, values in media:
            h = home(f"media: {case}", scan=False)
            h.known(MediaInfo={**base, **values}, Size=1000)
    stage.vars["homes"] = homes


def home_first(homes: list) -> str:
    return homes[-1][0].first


def items_of(run: Run, slug: str, look: str, label: str) -> None:
    """What the library has for one item: its files, which episode or track has
    which, and the item's own numbers."""
    kind, files, key = KINDS[run.app]
    item = run.stage.ids[slug]
    if all(a.status == 404 for a in run.get(f"/{kind}/{item}")):
        # Deleted on both: what its files answer says nothing more.
        return run.note(f"{look}: the item", label, f"/{kind}", FILES, ("gone", "gone"))
    listed = run.get(f"/{files}?{key}={item}")
    names = [{f["id"]: f.get("relativePath") or f.get("path") for f in a.body if isinstance(f, dict)} if a.status == 200 and isinstance(a.body, list) else {} for a in listed]
    run.note(f"{look}: files of the library", label, f"/{files}", FILES, tuple({n[f["id"]]: {k: v for k, v in f.items() if k not in ("id", "artist", "movie")} for f in a.body} if a.status == 200 else unusual.said(a) for n, a in zip(names, listed)))
    if run.app != "radarr":
        child, number, owned = ("episode", "episodeNumber", "episodeFileId") if run.app == "sonarr" else ("track", "absoluteTrackNumber", "trackFileId")
        answers = run.get(f"/{child}?{key}={item}")
        run.note(f"{look}: who has a file", label, f"/{child}", FILES, tuple({str(e[number]): n.get(e.get(owned), "none") for e in a.body} if a.status == 200 else unusual.said(a) for n, a in zip(names, answers)))
    keep = ("path", "statistics", "hasFile", "sizeOnDisk", "status", "movieFile", "rootFolderPath", "folder")
    run.note(f"{look}: the item", label, f"/{kind}", FILES,
             tuple({k: ({x: y for x, y in v.items() if x not in ("id",)} if k == "movieFile" else v) for k, v in a.body.items() if k in keep} if a.status == 200 else unusual.said(a) for a in run.get(f"/{kind}/{item}")))


def of_an_import(item: dict) -> dict:
    """A file of the manual import page, by what the page shows."""
    out = {k: v for k, v in item.items() if k not in ("id", "series", "movie", "artist", "album", "episodes", "tracks", "episodeFileId", "movieFileId")}
    for k in ("series", "movie", "artist", "album"):
        out[k] = (item.get(k) or {}).get("title") or (item.get(k) or {}).get("artistName")
    for k, number in (("episodes", "episodeNumber"), ("tracks", "absoluteTrackNumber")):
        out[k] = sorted(x.get(number) or 0 for x in item.get(k) or [])
    out["rejections"] = sorted(r.get("reason", "") for r in item.get("rejections") or [])
    return out


def by_path(clean):
    """A list as a table by path, so that one more file is one more line."""
    return lambda items: {str(i.get("relativePath") or i.get("existingPath") or i.get("path")): clean(i) for i in items}


def act_library(run: Run) -> None:
    kind, files, key = KINDS[run.app]
    for h, scan in run.stage.vars["homes"]:
        label = run.stage.labels[h.slug]
        if scan:
            body = {"sonarr": {"name": "RescanSeries", "seriesId": h.id}, "radarr": {"name": "RescanMovie", "movieId": h.id},
                    "lidarr": {"name": "RescanFolders", "folders": [h.path], "filter": "known", "addNewArtists": False, "artistIds": [h.id]}}[run.app]
            run.note("rescan: how it ended", label, "/command", ANSWER, run.command(body))
            items_of(run, h.slug, "rescan", label)
            if h.path:
                run.whole("manual import page", label, f"/manualimport?folder={urllib.parse.quote(h.path)}&filterExistingFiles=false" + (f"&{key}={h.id}" if run.app == "sonarr" else ""), DECISION, by_path(of_an_import))
        run.whole("names it would give", label, f"/rename?{key}={h.id}", DECISION, by_path(lambda i: i.get("newPath")))
    run.disk("rescan: the disk")
    run.whole("root folders", "the list", "/rootfolder", ANSWER, lambda b: {r["path"]: {k: v for k, v in r.items() if k not in ("id", "freeSpace", "totalSpace")} for r in b})
    for path in (ROOT[run.app], "/downloads/roots", "/downloads/roots/unreadable", "/downloads/roots/missing", "/downloads/roots/link", ""):
        run.whole("folder picker", path or "no path", f"/filesystem?path={urllib.parse.quote(path)}&includeFiles=true", ANSWER, lambda b: {k: v for k, v in b.items()} if path else sorted(d["path"] for d in b["directories"]))
    health(run, "of the library")
    every = {"sonarr": {"name": "RescanSeries"}, "radarr": {"name": "RescanMovie"}, "lidarr": {"name": "RescanFolders"}}[run.app]
    run.note("rescan of all: how it ended", "all", "/command", ANSWER, run.command(every))
    for h, scan in run.stage.vars["homes"]:
        if scan:
            items_of(run, h.slug, "rescan of all", run.stage.labels[h.slug])
    # What both rescans did alike is said once.
    for (look, label), seen in list(run.seen.items()):
        if look.startswith("rescan of all: ") and (one := run.seen.get((look.replace(" of all", ""), label))) and one.values[0] != one.values[1]:
            del run.seen[(look, label)]


def plant_files(stage: Stage) -> None:
    """Items to import into, to rename, to move and to delete: `steps` holds
    what is asked for each, in the order it is asked."""
    app = stage.app
    only_clones(stage)
    kind, files, key = KINDS[app]
    if app == "sonarr":
        stage.db.execute("UPDATE NamingConfig SET StandardEpisodeFormat = '{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}', SeasonFolderFormat = 'Season {season:00}', MultiEpisodeStyle = 0")
    elif app == "radarr":
        stage.db.execute("UPDATE NamingConfig SET StandardMovieFormat = '{Movie Title} ({Release Year}) {Quality Full}'")
    else:
        stage.db.execute("UPDATE NamingConfig SET RenameTracks = 1")
    for name, value in (("importextrafiles", "True"), ("extrafileextensions", "srt,nfo"), ("setpermissionslinux", "True"), ("chmodfolder", "775"), ("skipfreespacecheckwhenimporting", "True"), ("copyusinghardlinks", "False")):
        stage.config(name, value)
    steps: list[tuple] = []
    child = {"ReleaseDate": "2018-02-09 00:00:00Z"} if app == "lidarr" else {}

    def home(label: str, *args, **kwargs) -> Home:
        return Home(stage, label, *args, **{**kwargs, "child": {**child, **(kwargs.get("child") or {})}})

    # -- imports: what is asked by hand, so that no decision stands before it
    def bring(label: str, source: str | list | None = None, mode: str = "move", known: bool = False, n: tuple = (1,), quality: int | None = None, **kwargs) -> Home:
        h = home(f"import: {label}", **kwargs)
        drop = f"/downloads/drop/{h.slug}"
        sources = [source] if isinstance(source, str) else source or [f"{h.title} new.{h.ext}"]
        sources = [s if s.startswith("/") else f"{drop}/{s}" for s in (s.replace("{}", h.slug) for s in sources)]
        h.drop, h.sources = drop, sources
        body = {"name": "ManualImport", "importMode": mode, "files": []}
        for path in sources:
            one = {"path": path, "folderName": h.slug, key: h.id, "quality": {"quality": {"id": quality or (1 if app == "lidarr" else WEB_1080)}, "revision": {"version": 1, "real": 0, "isRepack": False}}, "languages": [{"id": 1, "name": "English"}], "releaseGroup": "NEW", "downloadId": ""}
            if app == "sonarr":
                one["episodeIds"] = [stage.ids.get(f"{h.slug}-{i}", i) for i in n]
            elif app == "lidarr":
                release = stage.row("AlbumReleases", "AlbumId = ?", stage.ids[f"{h.slug}-album"])["Id"]
                one |= {"albumId": stage.ids[f"{h.slug}-album"], "albumReleaseId": release, "trackIds": [stage.ids.get(f"{h.slug}-{i}", i) for i in n]}
            body["files"].append(one)
        if app == "lidarr":
            body["replaceExistingFiles"] = False
        h.body = body
        steps.append(("import", h, lambda run: run.command(body)))
        if known:
            h.file().known()
        return h

    def usual(h: Home) -> Home:
        return h.file(h.sources[0], n=1)

    for mode in ("move", "copy", "auto"):
        usual(bring(f"by {mode}", mode=mode)).folder().old(h_source(steps))
    usual(bring("folder of the item missing"))
    usual(bring("by copy, with subtitles beside", mode="copy")).folder().file(h_source(steps)[:-4] + ".en.srt", b"zz").file(h_source(steps)[:-4] + ".nfo", b"zz")
    usual(bring("with subtitles beside")).folder().file(h_source(steps)[:-4] + ".en.srt", b"zz").file(h_source(steps)[:-4] + ".srt", b"yy")
    for mode in ("move", "copy"):
        h = bring(f"a link, by {mode}", mode=mode).folder()
        h.file(f"{h.away}/real.{h.ext}").link(h.sources[0], f"{h.away}/real.{h.ext}")
        h = bring(f"a relative link, by {mode}", mode=mode).folder()
        h.file(f"{h.drop}/real.{h.ext}").link(h.sources[0], f"real.{h.ext}")
        h = bring(f"a broken link, by {mode}", mode=mode).folder()
        h.link(h.sources[0], "/downloads/nowhere/x.mkv")
        h = bring(f"through a linked folder, by {mode}", f"/downloads/drop/link-{{}}/new.{'mp3' if app == 'lidarr' else 'mkv'}", mode).folder()
        h.file(f"{h.away}/new.{h.ext}").link(f"/downloads/drop/link-{h.slug}", h.away)
        h = usual(bring(f"0 bytes, by {mode}", mode=mode)).folder()
        stage.disk[:] = [f for f in stage.disk if f[1] != h.sources[0]]
        h.file(h.sources[0], b"")
        h = usual(bring(f"unreadable, by {mode}", mode=mode)).folder().mode(h_source(steps), 0)
        h = usual(bring(f"from a folder without the right to write, by {mode}", mode=mode)).folder()
        h.mode(h.drop, 0o555)
        h = usual(bring(f"read-only, by {mode}", mode=mode)).folder().mode(h_source(steps), 0o444)
        # -- where it goes
        usual(bring(f"in place of a file, by {mode}", mode=mode, known=True)).file(h_first(steps)[:-4] + ".srt", b"old")
        h = usual(bring(f"in place of a file that is gone, by {mode}", mode=mode)).folder().known()
        h = usual(bring(f"over a file that is not in the library, by {mode}", mode=mode))
        h.file(data=b"not known")
        h = usual(bring(f"over a folder of that name, by {mode}", mode=mode))
        h.folder(h.first)
        h = usual(bring(f"folder of the item a link, by {mode}", mode=mode))
        h.folder(f"{h.away}/real").link("", f"{h.away}/real")
        if app != "radarr":
            h = usual(bring(f"inner folder a link, by {mode}", mode=mode)).folder()
            h.folder(f"{h.away}/real").link(h.sub, f"{h.away}/real")
        h = usual(bring(f"in place of a link, by {mode}", mode=mode))
        h.file(f"{h.away}/real.{h.ext}").link(h.first, f"{h.away}/real.{h.ext}").known()
        h = usual(bring(f"folder of the item without the right to write, by {mode}", mode=mode)).folder()
        h.mode("", 0o555)
        h = usual(bring(f"in place of a file, folder without the right to write, by {mode}", mode=mode, known=True))
        h.mode(h.usual, 0o555)
        h = usual(bring(f"folder with the set-group-id bit, by {mode}", mode=mode)).folder()
        h.mode("", 0o2775)
    for mode in ("move", "copy", "auto"):
        h = bring(f"the file that is there already, by {mode}", "/x", mode)
        h.sources = [h.at(h.first)]
        h.body["files"][0]["path"] = h.sources[0]
        h.file().known()
        h = bring(f"a file of the item's folder, by {mode}", "/x", mode)
        h.sources = [f"{h.path}/{h.usual}elsewhere.{h.ext}"]
        h.body["files"][0]["path"] = h.sources[0]
        h.file(h.sources[0])
    h = bring("root folder missing", path="/downloads/roots/missing/Unusual {}")
    usual(h)
    root_folder(stage, "/downloads/roots/missing")
    bring("missing").folder()
    h = bring("a folder", "{}-folder").folder()
    h.file(f"{h.sources[0]}/new.{h.ext}")
    for case, text in (("NFD", NFD), ("a quote", 'a"b'), ("a line break", "a\nb"), ("a backslash", "a\\b"), ("an emoji", "a\U0001F600b"), ("bytes that are no text", "a\udcffb"), ("a space at the end", "a ")):
        h = bring(f"file name with {case}", f"new {text}.{'mp3' if app == 'lidarr' else 'mkv'}").folder()
        usual(h)
    h = usual(bring("path with two slashes", "x"))
    h.sources = [f"{h.drop}//new.{h.ext}"]
    h.body["files"][0]["path"] = h.sources[0]
    h.file(f"{h.drop}/new.{h.ext}")
    if app != "radarr":
        h = bring("two files for one", ["first.mkv", "second.mkv"] if app == "sonarr" else ["first.mp3", "second.mp3"]).folder()
        for source in h.sources:
            h.file(source)
        usual(bring("one file for two", n=(1, 2))).folder()
        usual(bring("one file in place of two", n=(1, 2))).file().known().file(h_second(steps), n=2).known(h_second(steps), n=2)
        usual(bring("for one that does not exist", n=(999999,))).folder()
        usual(bring("for none", n=())).folder()
    for case, where in TITLE_CASES:
        usual(bring(f"title {case}", child={} if app == "radarr" else {"Title": where}, title=(where[:80] + " {}") if app == "radarr" else "Unusual {}", path=f"{ROOT[app]}/Item {{}}")).folder()

    # -- renames
    def rename(label: str, **kwargs) -> Home:
        h = home(f"rename: {label}", **kwargs)
        h.was = h.usual + f"was {h.slug} S01E01.{h.ext}"
        steps.append(("rename", h, lambda run: run.command({"name": "RenameFiles", key: h.id, "files": [stage.ids[f"{h.slug}-file{n}"] for n in (1, 2) if f"{h.slug}-file{n}" in stage.ids]})))
        return h

    h = rename("as usual")
    h.file(h.was).known(h.was)
    h = rename("with subtitles beside")
    h.file(h.was).known(h.was).file(h.was[:-4] + ".en.srt", b"zz")
    h = rename("another file has the name")
    h.file(h.was).known(h.was).file(data=b"not known")
    h = rename("a folder has the name")
    h.file(h.was).known(h.was).folder(h.first)
    h = rename("in another case")
    h.was = h.usual + h.name(1).upper()[:-3] + h.ext
    h.file(h.was).known(h.was)
    h = rename("in another case, the other is there too")
    h.was = h.usual + h.name(1).upper()[:-3] + h.ext
    h.file(h.was).known(h.was).file(data=b"not known")
    h = rename("folder in another case")
    if app != "radarr":
        h.was = h.sub.upper().replace(h.slug.upper(), h.slug) + h.name(1)
        h.file(h.was).known(h.was)
    h = rename("a link")
    h.file(f"{h.away}/real.{h.ext}").link(h.was, f"{h.away}/real.{h.ext}").known(h.was)
    h = rename("a relative link")
    h.file(f"{h.usual}../real.bak" if app != "radarr" else "real.bak").link(h.was, "../real.bak" if app != "radarr" else "real.bak").known(h.was)
    h = rename("inner folder a link")
    h.was = h.sub + f"was {h.slug}.{h.ext}"
    h.file(f"{h.away}/was {h.slug}.{h.ext}").link(h.sub, h.away).known(h.was)
    h = rename("a broken link")
    h.link(h.was, "/downloads/nowhere/x.mkv").known(h.was)
    h = rename("missing")
    h.folder().known(h.was)
    h = rename("folder without the right to write")
    h.file(h.was).known(h.was).mode(h.usual, 0o555)
    h = rename("file unreadable")
    h.file(h.was).known(h.was).mode(h.was, 0)
    h = rename("in another folder")
    h.was = f"Other/deep/was {h.slug}.{h.ext}"
    h.file(h.was).known(h.was)
    h = rename("in another folder, with other files")
    h.was = f"Other/was {h.slug}.{h.ext}"
    h.file(h.was).known(h.was).file("Other/notes.txt", b"zz")
    h = rename("ending in capitals")
    h.was = h.usual + f"was {h.slug}.{h.ext.upper()}"
    h.file(h.was).known(h.was)
    h = rename("name NFD on the disk, NFC in the library")
    h.was = h.usual + f"was {h.slug} {{}}.{h.ext}"
    h.file(h.was.format(NFD)).known(h.was.format(NFC))
    if app != "radarr":
        h = rename("two with their names exchanged")
        h.file(h.second).known(h.second, n=1).file(h.first, n=2).known(h.first, n=2)
        h = rename("two that get one name", child={"Title": "Same"} | ({"EpisodeNumber": 1} if app == "sonarr" else {}))
        other = h.usual + f"other {h.slug}.{h.ext}"
        h.file(h.was).known(h.was, n=1).file(other, n=2).known(other, n=2)
    for case, where in TITLE_CASES:
        h = rename(f"title {case}", child={"Title": where} if app != "radarr" else {}, title=(where[:80] + " {}") if app == "radarr" else "Unusual {}", path=f"{ROOT[app]}/Item {{}}")
        h.file(h.was).known(h.was)

    # -- moves of the whole item
    def move(label: str, to: str = "Moved {}", **kwargs) -> Home:
        h = home(f"move: {label}", **kwargs)
        h.to = to.format(h.slug) if to.startswith("/") else f"{ROOT[app]}/{to.format(h.slug)}"
        steps.append(("move", h, lambda run: moved_item(run, kind, h.id, h.to)))
        return h.file().known()

    move("as usual").file("notes.txt", b"zz").folder("Empty")
    move("to a folder with other files").file(f"{ROOT[app]}/Moved {h_slug(steps)}/there.txt", b"yy")
    h = move("to a folder with the same file")
    h.file(f"{h.to}/{h.first}", b"there before")
    h = move("to an empty folder")
    h.folder(h.to)
    move("in another case", "UNUSUAL {}")
    h = move("in another case, the other is there too", "UNUSUAL {}")
    h.file(f"{h.to}/there.txt", b"yy")
    move("to where it is", "Unusual {}")
    move("to where it is, with a slash at the end", "Unusual {}/")
    move("into itself", "Unusual {}/Deeper")
    h = move("into its own parent", path=f"{ROOT[app]}/{{}}/Inner", to="{}")
    move("into a folder that is not there", "New {}/deep/Moved")
    h = move("to a place without the right to write", "Closed {}/Moved")
    h.folder(f"{ROOT[app]}/Closed {h.slug}").mode(f"{ROOT[app]}/Closed {h.slug}", 0o555)
    h = move("to a path that is a file")
    h.stage.disk.append(("file", h.to, b"zz"))
    move("to another disk", "/downloads/other/Moved {}").old(h_first(steps))
    h = move("to another disk, with links", "/downloads/other/Moved {}")
    h.file(f"{h.away}/x.txt", b"zz").link("outside.txt", f"{h.away}/x.txt").link("folder", h.away).link("broken", "/downloads/nowhere").link("inside", "notes.txt").file("notes.txt", b"zz")
    h = move("to another disk, with a file unreadable", "/downloads/other/Moved {}")
    h.file("closed.txt", b"zz").mode("closed.txt", 0)
    h = move("with links")
    h.file(f"{h.away}/x.txt", b"zz").link("outside.txt", f"{h.away}/x.txt").link("folder", h.away).link("broken", "/downloads/nowhere").link("inside", "notes.txt").file("notes.txt", b"zz")
    h = home("move: a folder that is a link")
    h.file(f"{h.away}/{h.first}").link("", h.away).known()
    h.to = f"{ROOT[app]}/Moved {h.slug}"
    steps.append(("move", h, lambda run, h=h: moved_item(run, kind, h.id, h.to)))
    h = home("move: a folder that is not there").known()
    h.to = f"{ROOT[app]}/Moved {h.slug}"
    steps.append(("move", h, lambda run, h=h: moved_item(run, kind, h.id, h.to)))
    h = move("from a folder without the right to write")
    h.mode("", 0o555)
    move("from NFD to NFC", NFC + " {}", path=f"{ROOT[app]}/{NFD} {{}}")
    move("hidden files and modes").file(".hidden", b"zz").folder(".git").mode(".git", 0o2770)

    # -- deletions
    def delete(label: str, what: str = "item", **kwargs) -> Home:
        h = home(f"delete: {label}", **kwargs)
        steps.append(("delete", h, lambda run: deleted(run, f"/{files}/{stage.ids[h.slug + '-file1']}" if what == "file" else f"/{kind}/{h.id}?deleteFiles=true")))
        return h

    for bin_ in ("", ", to the recycle bin"):
        if bin_:
            steps.append(("setting", None, lambda run: set_bin(run)))
        delete("an item as usual" + bin_).file().known().file("notes.txt", b"zz").folder("Empty")
        h = delete("an item, folder a link" + bin_)
        h.file(f"{h.away}/{h.first}").link("", h.away).known()
        h = delete("an item, links within" + bin_).file().known()
        h.file(f"{h.away}/x.txt", b"zz").link("outside.txt", f"{h.away}/x.txt").link("folder", h.away).link("broken", "/downloads/nowhere")
        h = delete("an item, inner folder unreadable" + bin_).file().known().file("Closed/x.txt", b"zz")
        h.mode("Closed", 0)
        h = delete("an item, inner folder without the right to write" + bin_).file().known().file("Closed/x.txt", b"zz")
        h.mode("Closed", 0o555)
        delete("an item, folder missing" + bin_).known()
        h = delete("an item, its folder a file" + bin_).known()
        stage.disk.append(("file", h.path, b"zz"))
        h = delete("an item with another within its folder" + bin_).file().known()
        Home(stage, "delete: the one within" + bin_, h.path + "/Unusual {}").file().known()
        Home(stage, "delete: one that shares a folder, kept" + bin_, f"{ROOT[app]}/Shared{len(bin_)} {h.slug}").file().known()
        delete("one that shares a folder" + bin_, path=f"{ROOT[app]}/Shared{len(bin_)} {h.slug}").file().known()
        h = delete("an item whose folder is a root folder" + bin_, path="/downloads/roots/own-{}").file().known().file("notes.txt", b"zz")
        root_folder(stage, h.path)
        delete("an item, two slashes in its path" + bin_, path=f"{ROOT[app]}//Unusual {{}}").file().known()
        delete("an item, a slash at the end of its path" + bin_, path=f"{ROOT[app]}/Unusual {{}}/").file().known()
        delete("a file as usual" + bin_, "file").file().known().file("notes.txt", b"zz")
        delete("a file, the only one" + bin_, "file").file().known()
        delete("a file with subtitles beside" + bin_, "file").file().known().file(h_first(steps)[:-4] + ".en.srt", b"zz")
        h = delete("a file that is a link" + bin_, "file")
        h.file(f"{h.away}/real.{h.ext}").link(h.first, f"{h.away}/real.{h.ext}").known()
        h = delete("a file that is a broken link" + bin_, "file")
        h.link(h.first, "/downloads/nowhere/x.mkv").known()
        delete("a file that is gone" + bin_, "file").folder().known()
        delete("a file, its folder gone" + bin_, "file").known()
        h = delete("a file, folder without the right to write" + bin_, "file").file().known()
        h.mode(h.usual, 0o555)
        h = delete("a file unreadable" + bin_, "file").file().known()
        h.mode(h.first, 0)
        h = delete("a file, inner folder unreadable" + bin_, "file")
        h.file(h.sub + h.name(1)).known(h.sub + h.name(1)).mode(h.sub, 0)
        h = delete("a file, root folder missing" + bin_, "file", path="/downloads/roots/missing/Unusual {}").known()
        h = delete("a file, inner folder a link" + bin_, "file")
        h.file(f"{h.away}/{h.name(1)}").link(h.sub, h.away).known(h.sub + h.name(1))
    stage.vars["steps"] = steps


TITLE_CASES = [("of 300 characters", "x" * 300), ("of 200 characters of two bytes", "\u00e9" * 200), ("with an emoji", "a \U0001F600 b"), ("with forbidden characters", 'a/b\\c:d*e?f"g<h>i|j'), ("with dots at the end", "a..."), ("with spaces around", " a "), ("empty", ""), ("of dots", ".."),
               ("CON", "CON"), ("NFD", NFD), ("with a line break", "a\nb"), ("with a brace", "a {Quality} b"), ("with a step up", "../../a"), ("with an ampersand", "a & b"), ("with a curly quote", "a\u2019s"), ("in Cyrillic", "\u041f\u0440\u0438"), ("with a no-break space", "a\u00a0b")]


def h_source(steps: list) -> str:
    return steps[-1][1].sources[0]


def h_first(steps: list) -> str:
    return steps[-1][1].at(steps[-1][1].first)


def h_second(steps: list) -> str:
    return steps[-1][1].at(steps[-1][1].second)


def h_slug(steps: list) -> str:
    return steps[-1][1].slug


def moved_item(run: Run, kind: str, item: int, to: str) -> tuple:
    """Saves an item under another path and has its files moved."""
    bodies = tuple({**a.body, "path": to, "rootFolderPath": None} for a in run.get(f"/{kind}/{item}"))
    answers = run.each("PUT", f"/{kind}/{item}?moveFiles=true", bodies)
    run.settle()
    return tuple(a.status for a in answers)


def deleted(run: Run, path: str) -> tuple:
    answers = run.send("DELETE", path)
    run.settle()
    return tuple(a.status if a.status == 200 else unusual.said(a) for a in answers)


def set_bin(run: Run) -> tuple:
    bodies = tuple({**a.body, "recycleBin": "/downloads/bin"} for a in run.get("/config/mediamanagement"))
    return tuple(a.status for a in run.each("PUT", "/config/mediamanagement", bodies))


def act_files(run: Run) -> None:
    for look, h, ask in run.stage.vars["steps"]:
        ended = ask(run)
        if h is None:
            run.note("setting", "recycle bin", "", ANSWER, ended)
            continue
        label = run.stage.labels[h.slug]
        run.note(f"{look}: how it ended", label, "", ANSWER, ended)
        items_of(run, h.slug, look, label)
    run.settle()
    run.disk("the disk")
    kept = ("eventType", "sourceTitle", "data", "quality", "languages")
    run.split("history", "/history?page=1&pageSize=1000", clean=lambda r: {k: {x: y for x, y in v.items() if x != "fileId"} if k == "data" else v for k, v in r.items() if k in kept}, items=lambda b: b["records"])


# ----------------------------------------------------------- scene: state

NOWHERE = 99999  # the id of nothing


def moments(stage: Stage) -> list[tuple[str, str | None]]:
    """The classes of a date in the database, around now and at the ends."""
    return [("missing", None), ("the first day", "0001-01-01 00:00:00Z"), ("1900", "1900-01-01 00:00:00Z"), ("before 1970", "1969-12-31 23:00:00Z"), ("a year ago", stage.date(days=365)), ("a day ago", stage.date(days=1)), ("an hour ago", stage.date(hours=1)),
            ("in an hour", stage.date(hours=-1)), ("in a day", stage.date(days=-1)), ("in 40 days", stage.date(days=-40)), ("after 2038", "2050-01-01 00:00:00Z"), ("the last day", "9999-12-31 23:59:59Z")]


def plant_state(stage: Stage) -> None:
    {"prowlarr": plant_state_prowlarr}.get(stage.app, plant_state_library)(stage)


def tag(stage: Stage, slug: str) -> int:
    return stage.add("Tags", {}, Label=f"tag-{slug}")


def plant_state_library(stage: Stage) -> None:
    """What makes a whole list fail is left to the next scene (`alone`)."""
    app = stage.app
    template = stage.row("Indexers", "Implementation = 'Newznab'")
    rows = {t: stage.row(t) for t in ("History", "Blocklist", "DelayProfiles", "Indexers", "DownloadClients", "Notifications")}
    lists = stage.row("ImportLists") if app != "lidarr" else None
    only_clones(stage)
    stage.vars["template"] = template
    alone: list[tuple[str, object]] = []
    items: list[str] = []
    main = {"sonarr": "OriginalLanguage", "radarr": "OriginalLanguage", "lidarr": "MonitorNewItems"}[app]

    def item(label: str, changes: dict | None = None, child: dict | None = None, by_itself: bool = False) -> str | None:
        if by_itself:
            alone.append((label, lambda s: clone_item(s, label, changes, child=child)))
            return None
        items.append(clone_item(stage, label, changes, child=child))
        return items[-1]

    item("as usual")
    # -- dates
    if app == "sonarr":
        for case, moment in moments(stage):
            item(f"episodes aired: {case}", child={"AirDateUtc": moment, "AirDate": moment and moment[:10]})
        item("episodes aired: day alone", child={"AirDateUtc": None, "AirDate": stage.date(days=3)[:10]})
        item("episodes aired: moment alone", child={"AirDateUtc": stage.date(days=3), "AirDate": None})
        item("episodes aired: day not a date", child={"AirDateUtc": stage.date(days=3), "AirDate": "zz"}, by_itself=True)
        item("episodes aired: day empty", child={"AirDateUtc": stage.date(days=3), "AirDate": ""}, by_itself=True)
        for column in ("FirstAired", "LastAired", "LastInfoSync", "Added"):
            for case, moment in moments(stage)[:3] + moments(stage)[-1:]:
                item(f"{column} {case}", {column: moment}, by_itself=column == "Added" and moment is None)
        for case, moment in (("in a year", stage.date(days=-365)), ("6 hours ago", stage.date(hours=5, minutes=50)), ("over 6 hours ago", stage.date(hours=6, minutes=10)), ("over 12 hours ago", stage.date(hours=12, minutes=10)), ("over 30 days ago", stage.date(days=31))):
            for status, name in ((0, "continuing"), (1, "ended"), (2, "upcoming"), (-1, "deleted")):
                item(f"synchronized {case}, {name}", {"LastInfoSync": moment, "Status": status})
    elif app == "radarr":
        far = stage.date(days=2000)
        for column in ("InCinemas", "PhysicalRelease", "DigitalRelease"):
            for case, moment in moments(stage):
                if column != "InCinemas" and case in ("the first day", "the last day"):
                    continue  # as with the first of the three
                item(f"{column} {case}, the others missing", {**dict.fromkeys(("InCinemas", "PhysicalRelease", "DigitalRelease")), column: moment, "MinimumAvailability": 3}, by_itself=case in ("the first day", "the last day"))
        for days in (28, 32, 89, 91, 118, 122, 182):
            for column in ("InCinemas", "PhysicalRelease", "DigitalRelease"):
                item(f"{column} {days} days ago, synchronized over 12 hours ago", {**dict.fromkeys(("InCinemas", "PhysicalRelease", "DigitalRelease")), column: stage.date(days=days), "Status": 3, "LastInfoSync": stage.date(hours=12, minutes=10)})
        for availability in (0, 1, 2, 3, 8, 9):
            for case, dates in (("no date", (None, None, None)), ("in cinemas", (stage.date(days=5), None, None)), ("released", (far, far, None)), ("to come", (stage.date(days=-9), None, None))):
                item(f"available when {availability}: {case}", {**dict(zip(("InCinemas", "PhysicalRelease", "DigitalRelease"), dates)), "MinimumAvailability": availability, "Year": 0 if case == "no date" else 2021})
        for column in ("LastInfoSync", "Added"):
            for case, moment in moments(stage)[:3] + moments(stage)[-1:]:
                item(f"{column} {case}", {column: moment}, by_itself=column == "Added" and moment is None)
        for case, moment in (("in a year", stage.date(days=-365)), ("6 hours ago", stage.date(hours=5, minutes=50)), ("over 12 hours ago", stage.date(hours=12, minutes=10)), ("over 30 days ago", stage.date(days=31)), ("over 180 days ago", stage.date(days=181))):
            for status, name in ((0, "tba"), (1, "announced"), (2, "in cinemas"), (3, "released"), (-1, "deleted")):
                item(f"synchronized {case}, {name}", {"LastInfoSync": moment, "Status": status, "InCinemas": far, "PhysicalRelease": far, "DigitalRelease": None})
        for case, year in (("0", 0), ("-1", -1), ("1", 1), ("far", 99999)):
            item(f"year {case}", {"Year": year})
        item("secondary year", {"SecondaryYear": 1999})
        item("collection that does not exist", {"CollectionTmdbId": NOWHERE, "CollectionTitle": "zz"})
        item("popularity missing", {"Popularity": None})
        item("ratings empty", {"Ratings": {}})
        item("ratings missing", {"Ratings": None}, by_itself=True)
        item("metadata missing", {"MovieMetadataId": NOWHERE}, by_itself=True)
    else:
        for case, moment in moments(stage):
            item(f"album released: {case}", child={"ReleaseDate": moment})
        for column in ("LastInfoSync", "Added"):
            for case, moment in moments(stage)[:3] + moments(stage)[-1:]:
                item(f"{column} {case}", {column: moment}, by_itself=column == "Added" and moment is None)
        for case, moment in (("in a year", stage.date(days=-365)), ("over 12 hours ago", stage.date(hours=12, minutes=10)), ("over 2 days ago", stage.date(days=2, hours=1)), ("over 30 days ago", stage.date(days=31))):
            for status, name in ((0, "continuing"), (1, "ended"), (-1, "deleted")):
                item(f"synchronized {case}, {name}", {"LastInfoSync": moment, "Status": status})
        for case, child in (("type unknown", {"AlbumType": "zz"}), ("type empty", {"AlbumType": ""}), ("title empty", {"Title": ""}), ("not monitored", {"Monitored": 0}), ("any release", {"AnyReleaseOk": 0})):
            item(f"album {case}", child=child)
        item("album secondary type unknown", child={"SecondaryTypes": [99]}, by_itself=True)
        for case, sql in (("without a release", "DELETE FROM AlbumReleases WHERE AlbumId = ?"), ("without a monitored release", "UPDATE AlbumReleases SET Monitored = 0 WHERE AlbumId = ?"), ("whose release has no media", "UPDATE AlbumReleases SET Media = '[]', TrackCount = 0 WHERE AlbumId = ?")):
            slug = item(f"album {case}")
            stage.db.execute(sql, (stage.ids[f"{slug}-album"],))
        def two_releases(s: Stage) -> None:
            slug = clone_item(s, "album with two monitored releases")
            s.add("AlbumReleases", s.row("AlbumReleases", "AlbumId = ?", s.ids[f"{slug}-album"]), ForeignReleaseId=mbid(900000 + len(s.labels), 9))
        alone.append(("album with two monitored releases", two_releases))
        item("metadata profile missing", {"MetadataProfileId": NOWHERE})
    # -- what refers to nothing
    for case, value in (("missing", NOWHERE), ("0", 0)):
        item(f"quality profile {case}", {"QualityProfileId": value}, by_itself=True)
    for case, value in (("of nothing", [NOWHERE]), ("twice the same", [1, 1]), ("negative", [-1]), ("one of nothing, one that is", [1, NOWHERE])):
        item(f"tags {case}", {"Tags": value}, by_itself=case == "twice the same")
    item("tags null", {"Tags": None}, by_itself=True)
    item("title empty", {"Title": "", "SortTitle": ""} if app != "lidarr" else {"Name": "", "SortName": ""})
    for case, value in (("unknown", 99), ("negative", -7)):
        item(f"status {case}", {"Status": value})
    for case, value in (("unknown", 999), ("negative", -3)):
        item(f"{main} {case}", {main: value}, by_itself=True)
    if app == "sonarr":
        for column, value in (("SeriesType", 9), ("Runtime", 0), ("Runtime", -1), ("Year", 0), ("Year", 99999), ("AirTime", "zz"), ("AirTime", ""), ("AirTime", None), ("AirTime", "25:00"), ("Network", None), ("Seasons", []), ("Certification", None), ("MonitorNewItems", 9), ("TvdbId", 0), ("TvdbId", -1)):
            item(f"{column} {'missing' if value is None else value if value != '' else 'empty'}", {column: value})
        item("Seasons null", {"Seasons": None}, by_itself=True)
        item("season not in the list of seasons", child={"SeasonNumber": 7})
        item("episodes of one number", child={"EpisodeNumber": 1}, by_itself=True)
        item("episodes without a title", child={"Title": None})
        item("episodes, number 0", child={"EpisodeNumber": 0})
        item("episodes, last search in the future", child={"LastSearchTime": stage.date(days=-9)})
        item("episodes, last season", child={"FinaleType": "zz"})
        orphan = stage.slug("episode of no series")
        stage.add("Episodes", stage.row("Episodes"), SeriesId=NOWHERE, Title=f"Lost {orphan}", AirDateUtc=stage.date(days=2), AirDate=stage.date(days=2)[:10], EpisodeFileId=0, Monitored=1)
    # -- files
    child, owned = {"sonarr": ("Episodes", "EpisodeFileId"), "radarr": ("Movies", "MovieFileId"), "lidarr": ("Tracks", "TrackFileId")}[app]
    slug = item("file that does not exist")
    stage.db.execute(f"UPDATE {child} SET {owned} = ? WHERE Id = ?", (NOWHERE, stage.ids[slug if app == "radarr" else f"{slug}-1"]))

    def quality(value, version: int = 1) -> dict:
        return {"quality": value, "revision": {"version": version, "real": 0, "isRepack": False}}

    low = {"lidarr": 1}.get(app, 1)
    files = [("as usual, below the cutoff", {"Quality": quality(low)}), ("of unknown quality", {"Quality": quality(0)}), ("size 0", {"Size": 0}), ("size negative", {"Size": -5}), ("size very large", {"Size": 2**60}), ("added on the first day", {"DateAdded": "0001-01-01 00:00:00Z"}),
             ("without a scene name", {"SceneName": ""}), ("flags unknown", {"IndexerFlags": 99999}), ("revision 0", {"Quality": quality(low, 0)}), ("media information empty", {"MediaInfo": {}})]
    if app != "lidarr":
        files += [("no language", {"Languages": []}), ("path outside", {"RelativePath": "/etc/passwd"}), ("path empty", {"RelativePath": ""})]
    if app == "sonarr":
        files += [("release type unknown", {"ReleaseType": 9}), ("of another season", {"SeasonNumber": 9})]
    bad_files = [("language not in the list", {"Languages": [999]})] if app != "lidarr" else []
    bad_files += [("quality not in the list", {"Quality": quality(999)}), ("quality null", {"Quality": None}), ("languages null", {"Languages": None})][:None if app != "lidarr" else 2]
    for case, changes in files:
        h = Home(stage, f"file {case}")
        items.append(h.slug)
        h.known(**changes)
    for case, changes in bad_files:
        alone.append((f"file {case}", lambda s, case=case, changes=changes: Home(s, f"file {case}").known(**changes)))
    lost = stage.slug("file of no item")
    table = {"sonarr": "EpisodeFiles", "radarr": "MovieFiles", "lidarr": "TrackFiles"}[app]
    path = {"RelativePath": f"{lost}.mkv"} if app != "lidarr" else {"Path": f"/music/{lost}/x.mp3"}
    stage.add(table, stage.row(table), **path, **{"sonarr": {"SeriesId": NOWHERE}, "radarr": {"MovieId": NOWHERE}, "lidarr": {"AlbumId": NOWHERE}}[app])
    # -- history and blocklist
    ref = {"sonarr": ("SeriesId", "EpisodeId"), "radarr": ("MovieId",), "lidarr": ("ArtistId", "AlbumId")}[app]
    holder = items[0]
    here = (stage.ids[holder], stage.ids.get(f"{holder}-album" if app == "lidarr" else f"{holder}-1"))
    text = {"SourceTitle": "{}"}
    past = [(f"event {n}", {"EventType": n}) for n in (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 99, -1)]
    past += [("data empty", {"Data": {}}), ("data of numbers", {"Data": {"age": "zz", "size": "-1", "publishedDate": "zz"}}), ("date the first day", {"Date": "0001-01-01 00:00:00Z"}), ("date in the future", {"Date": "9999-12-31 23:59:59Z"}), ("no download id", {"DownloadId": None}), ("download id empty", {"DownloadId": ""}),
             ("of no item", dict.fromkeys(ref, NOWHERE)), ("of no item, id 0", dict.fromkeys(ref, 0)), ("quality unknown", {"Quality": quality(0)})]
    if app != "radarr":
        past.append((f"of no {ref[1][:-2].lower()}", {ref[1]: NOWHERE}))
    bad_past = [("quality not in the list", {"Quality": quality(999)}), ("data null", {"Data": None}), ("date missing", {"Date": None})]
    if app != "lidarr":
        past.append(("no language", {"Languages": []}))
        bad_past.append(("language not in the list", {"Languages": [999]}))

    def event(s: Stage, case: str, changes: dict) -> None:
        slug = s.slug(f"history: {case}")
        base = {**rows["History"], **dict(zip(ref, here)), "Date": s.date(days=1), "EventType": 1, "DownloadId": f"id-{slug}"}
        s.add("History", base, **{**changes, **{k: v.format(slug) for k, v in text.items()}})

    def blocked(s: Stage, case: str, changes: dict) -> None:
        slug = s.slug(f"blocklist: {case}")
        base = {**rows["Blocklist"], ref[0]: here[0], "Date": s.date(days=1)}
        if app != "radarr":
            many = "EpisodeIds" if app == "sonarr" else "AlbumIds"
            base[many] = [here[1]]
        s.add("Blocklist", base, **{**changes, "SourceTitle": slug})

    for case, changes in past:
        event(stage, case, changes)
    for case, changes in bad_past:
        alone.append((f"history: {case}", lambda s, case=case, changes=changes: event(s, case, changes)))
    held = [("as usual", {}), ("of no item", {ref[0]: NOWHERE}), ("date the first day", {"Date": "0001-01-01 00:00:00Z"}), ("published date missing", {"PublishedDate": None}), ("size missing", {"Size": None}), ("protocol unknown", {"Protocol": 9 if app != "lidarr" else "zz"}), ("protocol missing", {"Protocol": None}), ("indexer missing", {"Indexer": None}), ("message missing", {"Message": None}), ("quality unknown", {"Quality": quality(0)})]
    if app == "sonarr":
        held += [("episodes of nothing", {"EpisodeIds": [NOWHERE]}), ("no episode", {"EpisodeIds": []})]
    for case, changes in held:
        blocked(stage, case, changes)
    for case, changes in (("quality not in the list", {"Quality": quality(999)}), ("quality null", {"Quality": None})):
        alone.append((f"blocklist: {case}", lambda s, case=case, changes=changes: blocked(s, case, changes)))
    # -- releases held back
    def held_back(s: Stage, case: str, changes: dict | None = None, release: dict | None = None, parsed: dict | None = None, slug: str | None = None) -> str:
        slug = slug or clone_item(s, f"held back: {case}")
        row = pending(s, slug, release or {}, parsed or {})
        s.add("PendingReleases", {}, **{**row, **(changes or {})})
        return slug

    waits = [(f"reason {n}", {"Reason": n}) for n in (0, 1, 2, 9, -1)]
    waits += [("of no item", {ref[0]: NOWHERE}), ("added on the first day", {"Added": "0001-01-01 00:00:00Z"}), ("added in the future", {"Added": stage.date(days=-9)}), ("title empty", {"Title": ""})]
    if app != "lidarr":
        waits += [("more about it missing", {"AdditionalInfo": None}), ("more about it empty", {"AdditionalInfo": "{}"})]
    for case, changes in waits:
        held_back(stage, case, changes)
    for case, release in (("indexer that does not exist", {"indexerId": NOWHERE, "indexer": "Gone"}), ("indexer missing", {"indexer": None}), ("size 0", {"size": 0}), ("size missing", {"size": None}), ("published on the first day", {"publishDate": "0001-01-01T00:00:00Z"}), ("a torrent", {"downloadProtocol": "TorrentDownloadProtocol" if app == "lidarr" else "torrent"}), ("languages missing", {"languages": None})):
        held_back(stage, case, release={**release} if release.get("size", 1) is not None else {"size": 0})
    if app == "sonarr":
        for case, parsed in (("episode it has not", {"episodeNumbers": [77]}), ("no episode", {"episodeNumbers": []}), ("a whole season", {"episodeNumbers": [], "fullSeason": True}), ("two episodes", {"episodeNumbers": [1, 2]}), ("no language", {"languages": []})):
            held_back(stage, case, parsed=parsed)
    slug = held_back(stage, "two of one item, the better last")
    held_back(stage, "", parsed={"quality": {"quality": {"id": 7, "name": "FLAC 24bit"} if app == "lidarr" else 19, "revision": {"version": 1, "real": 0, "isRepack": False}}}, slug=slug)
    slug = held_back(stage, "twice the same")
    held_back(stage, "", slug=slug)
    for case, changes in (("release null", {"Release": "null"}), ("release empty", {"Release": "{}"}), ("what was read null", {{"sonarr": "ParsedEpisodeInfo", "radarr": "ParsedMovieInfo", "lidarr": "ParsedAlbumInfo"}[app]: "null"}), ("what was read empty", {{"sonarr": "ParsedEpisodeInfo", "radarr": "ParsedMovieInfo", "lidarr": "ParsedAlbumInfo"}[app]: "{}"}), ("release that is no JSON", {"Release": "{zz"})):
        alone.append((f"queue: {case}", lambda s, case=case, changes=changes: held_back(s, case, changes)))
    for case, release in (("protocol unknown", {"downloadProtocol": "zz"}), ("published on the last day", {"publishDate": "9999-12-31T23:59:59Z"})):
        alone.append((f"queue: {case}", lambda s, case=case, release=release: held_back(s, case, release=release)))
    # -- profiles, each with an item of its own that a release is offered for
    base = stage.row("QualityProfiles", "Name = 'Any'")
    kinds = json.loads(base["Items"])
    profiles = [("cutoff not allowed", {"Items": [{**q, "allowed": q.get("id", q.get("quality")) != base["Cutoff"]} for q in kinds]}), ("no upgrades", {"UpgradeAllowed": 0}),
                ("formats empty", {"FormatItems": []}), ("format that does not exist", {"FormatItems": [{"format": NOWHERE, "score": 5}]}), ("least score above all", {"MinFormatScore": 100}), ("least score negative", {"MinFormatScore": -100}), ("name empty", {"Name": ""})]
    for case, changes in profiles:
        new = stage.add("QualityProfiles", base, **{"Name": f"profile {case}", **changes})
        item(f"quality profile: {case}", {"QualityProfileId": new})
    for case, changes in (("nothing allowed", {"Items": [{**q, "allowed": False} for q in kinds]}), ("cutoff not in the list", {"Cutoff": 999}), ("cutoff 0", {"Cutoff": 0}), ("no quality", {"Items": []}), ("quality not in the list", {"Items": [*kinds, {"quality": 999, "items": [], "allowed": True}]})):
        def profile(s: Stage, case=case, changes=changes) -> None:
            clone_item(s, f"quality profile: {case}", {"QualityProfileId": s.add("QualityProfiles", base, **{"Name": f"profile {case}", **changes})})
        alone.append((f"quality profile: {case}", profile))
    if app == "lidarr":
        def delayed(usenet: int, torrent: int = 0, on: bool = True, **more) -> dict:
            return {"Items": [{"name": "Usenet", "protocol": "UsenetDownloadProtocol", "allowed": on, "delay": usenet}, {"name": "Torrent", "protocol": "TorrentDownloadProtocol", "allowed": True, "delay": torrent}], "BypassIfHighestQuality": 0, **more}
    else:
        def delayed(usenet: int, torrent: int = 0, on: bool = True, **more) -> dict:
            return {"UsenetDelay": usenet, "TorrentDelay": torrent, "EnableUsenet": int(on), "EnableTorrent": 1, "BypassIfHighestQuality": 0, **more}
    month = 60 * 24 * 30
    for i, (case, changes) in enumerate([("of a month", delayed(month * 30)), ("ended", delayed(1)), ("negative", delayed(-5)), ("of the largest number", delayed(2**31 - 1)), ("usenet not allowed", delayed(0, on=False)), ("passed by the best quality", delayed(month * 30, BypassIfHighestQuality=1)),
                                         ("passed by a score", delayed(month * 30, BypassIfAboveCustomFormatScore=1, MinimumCustomFormatScore=-1)), ("without a tag of its own", delayed(month * 30, Tags=[NOWHERE])), ("order as another", delayed(month * 30, Order=1))]):
        slug = item(f"delay profile: {case}")
        t = tag(stage, slug)
        stage.db.execute(f"UPDATE {'Series' if app == 'sonarr' else 'Movies' if app == 'radarr' else 'Artists'} SET Tags = ? WHERE Id = ?", (json.dumps([t]), stage.ids[slug]))
        stage.add("DelayProfiles", rows["DelayProfiles"], **{"Order": i + 1, "Tags": [t], **changes})
    blank = {"Enabled": 1, "IndexerId": 0, "Required": [], "Ignored": [], "Tags": [], **({"Name": "x"} if app != "lidarr" else {})}
    words_of = lambda *w: list(w)  # noqa: E731
    for case, changes in [("must contain, there", {"Required": words_of("grp")}), ("must contain, not there", {"Required": words_of("zz")}), ("must contain one of two", {"Required": words_of("zz", "GRP")}), ("must not contain, there", {"Ignored": words_of("grp")}), ("a pattern", {"Ignored": words_of("/g.p$/i")}), ("a pattern, case kept", {"Ignored": words_of("/g.p$/")}),
                          ("a pattern that is not valid", {"Ignored": words_of("/(/")}), ("a pattern with a look-behind", {"Ignored": words_of("/(?<!DL.*)-GRP/")}), ("a word empty", {"Ignored": words_of("")}), ("a word with a space", {"Ignored": words_of("web dl")}), ("a slash alone", {"Ignored": words_of("/")}), ("disabled", {"Ignored": words_of("grp"), "Enabled": 0}),
                          ("indexer that does not exist", {"Ignored": words_of("grp"), "IndexerId": NOWHERE}), ("nothing in it", {}), ("must and must not", {"Required": words_of("grp"), "Ignored": words_of("grp")})]:
        slug = item(f"release profile: {case}")
        t = tag(stage, slug)
        stage.db.execute(f"UPDATE {'Series' if app == 'sonarr' else 'Movies' if app == 'radarr' else 'Artists'} SET Tags = ? WHERE Id = ?", (json.dumps([t]), stage.ids[slug]))
        stage.add("ReleaseProfiles", {"Id": None}, **{**blank, "Tags": [t], **changes})
    # -- providers
    far, soon = stage.date(days=-1), stage.date(hours=1)
    stage.vars["indexers for"] = items
    off = {k: 0 for k in ("EnableRss", "EnableAutomaticSearch", "EnableInteractiveSearch")}
    for case, changes, status in [("disabled", off, None), ("disabled, set aside", off, far), ("set aside", {}, far), ("set aside until an hour ago", {}, soon), ("for searches alone", {"EnableRss": 0}, None), ("tag of nothing", {"Tags": [NOWHERE]}, None), ("client that does not exist", {"DownloadClientId": NOWHERE}, None), ("priority 0", {"Priority": 0}, None), ("priority 99", {"Priority": 99}, None)]:
        slug = stage.slug(f"indexer: {case}")
        new = stage.add("Indexers", {**template, "Settings": {**json.loads(template["Settings"]), "baseUrl": f"http://{slug}.feeds", "apiKey": KEY}, "Name": f"Indexer {slug}", "Tags": [], "DownloadClientId": 0, "EnableRss": 1, "EnableAutomaticSearch": 1, "EnableInteractiveSearch": 1}, **changes)
        stage.feeds[slug] = feed_xml(item_xml(Item(""), slug, release_title(app, f"Unusual {holder}"), stage.port))
        if status:
            stage.add("IndexerStatus", {"Id": None}, ProviderId=new, InitialFailure=stage.date(days=2), MostRecentFailure=stage.date(hours=2), EscalationLevel=5, DisabledTill=status)
    ghost = {"ProviderId": NOWHERE, "InitialFailure": stage.date(days=2), "MostRecentFailure": stage.date(hours=2), "EscalationLevel": 99, "DisabledTill": far}
    stage.add("IndexerStatus", {"Id": None}, **ghost)
    stage.add("DownloadClientStatus", {"Id": None}, **ghost)
    for case, changes in [("disabled", {"Enable": 0}), ("priority 0", {"Enable": 0, "Priority": 0}), ("tag of nothing", {"Enable": 0, "Tags": [NOWHERE]})]:
        stage.add("DownloadClients", rows["DownloadClients"], **{"Name": f"Client {stage.slug('download client: ' + case)}", **changes})
    stage.add("Notifications", rows["Notifications"], Name=f"Notice {stage.slug('notification: tag of nothing')}", Tags=[NOWHERE])
    if lists:
        profile = "QualityProfileId"
        enabled = "Enabled" if app == "radarr" else "EnableAutomaticAdd"
        for case, changes in [("as usual", {}), ("disabled", {enabled: 0}), ("root folder that is missing", {"RootFolderPath": "/downloads/no-such-root"}), ("root folder that is missing, disabled", {"RootFolderPath": "/downloads/no-such-root-either", enabled: 0}), ("root folder empty", {"RootFolderPath": ""}), ("profile of nothing", {profile: NOWHERE}), ("tag of nothing", {"Tags": [NOWHERE]})]:
            stage.add("ImportLists", {**lists, "Tags": []}, **{"Name": f"List {stage.slug('import list: ' + case)}", **changes})
    for table, values in (("Indexers", {"Implementation": "Zz", "ConfigContract": "ZzSettings"}), ("DownloadClients", {"Implementation": "Zz", "ConfigContract": "ZzSettings"}), ("Notifications", {"Implementation": "Zz", "ConfigContract": "ZzSettings"})):
        alone.append((f"{table}: of an unknown kind", lambda s, table=table, values=values: s.add(table, rows[table], **{"Name": f"Zz {s.slug(f'{table}: of an unknown kind')}", **values})))
        alone.append((f"{table}: settings empty", lambda s, table=table: s.add(table, rows[table], Name=f"Zz {s.slug(f'{table}: settings empty')}", Settings="{}")))
    offer_each(stage, items, template)
    stage.vars["alone"] = alone


def offer_each(stage: Stage, items: list[str], template: dict) -> None:
    """A release for every item, all of which the RSS brings."""
    offers = [item_xml(Item(""), slug, release_title(stage.app, f"Unusual {slug}"), stage.port) for slug in items]
    for at in range(0, len(offers), 90):
        stage.feeds[f"offers-{at}"] = feed_xml("".join(offers[at:at + 90]))
        stage.add("Indexers", {**template, "Settings": {**json.loads(template["Settings"]), "baseUrl": f"http://offers-{at}.feeds", "apiKey": KEY}, "Name": f"offers-{at}", "Tags": [], "DownloadClientId": 0, "EnableRss": 1, "EnableAutomaticSearch": 0, "EnableInteractiveSearch": 0})


def pending(stage: Stage, slug: str, release: dict, parsed: dict) -> dict:
    """A row of the releases held back, as the original writes it."""
    app, title = stage.app, release_title(stage.app, f"Unusual {slug}")
    base = f"http://127.0.0.1:{stage.port}/newznab/details/{slug}"
    revision = {"version": 1, "real": 0, "isRepack": False}
    release = {"guid": base, "title": title, "size": USUAL_SIZE, "downloadUrl": f"http://{slug}.feeds/{slug}.nzb", "infoUrl": base, "commentUrl": base, "indexerId": 1, "indexer": "Held", "indexerPriority": 25,
               "downloadProtocol": "UsenetDownloadProtocol" if app == "lidarr" else "usenet", "publishDate": "2025-01-10T03:12:05Z", "languages": [], "age": 715, "ageHours": 17164.2, "ageMinutes": 1029854.5, **release}
    row = {"Title": title, "Added": stage.date(hours=1), "Reason": 0, "Release": release}
    if app == "sonarr":
        parsed = {"releaseTitle": title, "seriesTitle": f"Unusual {slug}", "seriesTitleInfo": {"title": f"Unusual {slug}", "titleWithoutYear": f"Unusual {slug}", "year": 0}, "quality": {"quality": WEB_1080, "revision": revision}, "seasonNumber": 1, "episodeNumbers": [1], "absoluteEpisodeNumbers": [],
                  "specialAbsoluteEpisodeNumbers": [], "languages": [0], "fullSeason": False, "releaseGroup": "GRP", "releaseHash": "", "seasonPart": 0, "releaseType": "singleEpisode", **parsed}
        return {**row, "SeriesId": stage.ids[slug], "ParsedEpisodeInfo": parsed, "AdditionalInfo": {"seriesMatchType": "title", "releaseSource": "rss"}}
    if app == "radarr":
        parsed = {"movieTitles": [f"Unusual {slug}"], "originalTitle": title, "releaseTitle": title, "simpleReleaseTitle": title, "quality": {"quality": WEB_1080, "revision": revision}, "languages": [0], "releaseGroup": "GRP", "releaseHash": "", "edition": "", "year": 2021, "imdbId": "", "tmdbId": 0, **parsed}
        return {**row, "MovieId": stage.ids[slug], "ParsedMovieInfo": parsed, "AdditionalInfo": {"movieMatchType": "title", "releaseSource": "rss"}}
    parsed = {"releaseTitle": title, "albumTitle": f"Record {slug}", "artistName": f"Unusual {slug}", "artistTitleInfo": {"title": f"Unusual {slug}", "year": 0}, "quality": {"quality": {"id": 6, "name": "FLAC"}, "revision": revision}, "releaseDate": "2018", "discography": False, "releaseGroup": "GRP", "releaseHash": "", **parsed}
    return {**row, "ArtistId": stage.ids[slug], "ParsedAlbumInfo": parsed}


def plant_state_prowlarr(stage: Stage) -> None:
    template, event = stage.row("Indexers", "Implementation = 'Newznab'"), stage.row("History")
    cardigann, link = stage.row("Indexers", "Implementation = 'Cardigann'"), stage.row("Applications")
    plant_nothing_else(stage)
    stage.db.execute("DELETE FROM History")
    settings = json.loads(template["Settings"])

    def indexer(s: Stage, case: str, changes: dict | None = None, more: dict | None = None, base: dict | None = None) -> int:
        slug = s.slug(f"indexer: {case}")
        base = base or {**template, "Settings": {**settings, "baseUrl": f"http://{slug}.feeds", "apiKey": KEY, **(more or {})}}
        s.feeds[slug] = feed_xml(item_xml(Item(""), slug, TITLES["prowlarr"].format(""), s.port))
        return s.add("Indexers", base, **{"Name": f"Indexer {slug}", "Enable": 1, "Tags": [], "AppProfileId": 1, "DownloadClientId": 0, "Added": "2026-01-01 00:00:00Z", "Priority": 25, "Redirect": 0, **(changes or {})})

    first = indexer(stage, "as usual")
    for case, changes in [("sync profile of nothing", {"AppProfileId": NOWHERE}), ("sync profile 0", {"AppProfileId": 0}), ("tag of nothing", {"Tags": [NOWHERE]}), ("tag twice", {"Tags": [1, 1]}), ("client that does not exist", {"DownloadClientId": NOWHERE}), ("priority 0", {"Priority": 0}), ("priority 99", {"Priority": 99}), ("disabled", {"Enable": 0}), ("added on the first day", {"Added": "0001-01-01 00:00:00Z"}),
                          ("added in the future", {"Added": "9999-12-31 23:59:59Z"}), ("redirects", {"Redirect": 1})]:
        indexer(stage, case, changes)
    for case, value in [("empty", ""), ("past", stage.date(days=3)[:10]), ("today", stage.date()[:10]), ("in 3 days", stage.date(days=-3)[:10]), ("in 20 days", stage.date(days=-20)[:10]), ("far", "2099-01-01"), ("not a date", "zz"), ("in another layout", "31/12/2020"), ("the first day", "0001-01-01"), ("missing", None)]:
        indexer(stage, f"account ends: {case}", more={"vipExpiration": value})
    for case, more in [("address empty", {"baseUrl": ""}), ("address not valid", {"baseUrl": "zz"}), ("path empty", {"apiPath": ""}), ("key empty", {"apiKey": ""}), ("capabilities empty", {"capabilities": {}}), ("capabilities missing", {"capabilities": None})]:
        indexer(stage, case, more=more)
    for case, moment in [("set aside", stage.date(days=-1)), ("set aside until an hour ago", stage.date(hours=1))]:
        stage.add("IndexerStatus", {"Id": None}, ProviderId=indexer(stage, case), InitialFailure=stage.date(days=2), MostRecentFailure=stage.date(hours=2), EscalationLevel=5, DisabledTill=moment)
    stage.add("IndexerStatus", {"Id": None}, ProviderId=NOWHERE, InitialFailure=stage.date(days=2), MostRecentFailure=stage.date(hours=2), EscalationLevel=99, DisabledTill=stage.date(days=-1))
    slow = json.loads(event["Data"])

    def happened(s: Stage, case: str, changes: dict, data: dict | None = None) -> None:
        slug = s.slug(f"history: {case}")
        s.add("History", event, **{"IndexerId": first, "Date": s.date(hours=1), "Data": {**slow, "query": slug, **(data or {})}, **changes})

    for case, changes, data in [*((f"event {n}", {"EventType": n}, {}) for n in (0, 1, 2, 3, 4, 5, 99, -1)), ("failed", {"Successful": 0}, {}), ("of no indexer", {"IndexerId": NOWHERE}, {}), ("of no indexer, 0", {"IndexerId": 0}, {}), ("date the first day", {"Date": "0001-01-01 00:00:00Z"}, {}), ("date in the future", {"Date": "9999-12-31 23:59:59Z"}, {}),
                                ("time empty", {}, {"elapsedTime": ""}), ("time text", {}, {"elapsedTime": "zz"}), ("time negative", {}, {"elapsedTime": "-5"}), ("time above 32 bits", {}, {"elapsedTime": "99999999999"}), ("time missing", {}, {"elapsedTime": None}), ("source empty", {}, {"source": ""}), ("source missing", {}, {"source": None}), ("cached", {}, {"cached": "1"}), ("host missing", {}, {"host": None})]:
        happened(stage, case, changes, data)
    for case, changes in [("tag of nothing", {"Tags": [NOWHERE]}), ("level unknown", {"SyncLevel": 9}), ("level 0", {"SyncLevel": 0})]:
        stage.add("Applications", link, **{"Name": f"App {stage.slug('application: ' + case)}", "Tags": [], **changes})
    alone = [(f"history: {case}", lambda s, case=case, changes=changes: happened(s, case, changes)) for case, changes in [("data null", {"Data": None}), ("data empty", {"Data": {}}), ("date missing", {"Date": None})]]
    alone += [(f"indexer: {case}", lambda s, case=case, changes=changes, base=base: indexer(s, case, changes, base=base)) for case, changes, base in [
        ("of an unknown kind", {"Implementation": "Zz", "ConfigContract": "ZzSettings"}, template), ("settings empty", {"Settings": "{}"}, template), ("tags null", {"Tags": None}, template), ("definition that does not exist", {"Settings": {"definitionFile": "zz-no-such", "extraFieldData": {}}}, cardigann), ("definition missing", {"Settings": "{}"}, cardigann)]]
    stage.vars["alone"] = alone


# Unarr does not start with one of these: each has a round of its own, or the
# others of its round would not be compared.
NO_START = {"Added missing", "episodes aired: day not a date", "tags twice the same", "queue: release that is no JSON"}


def plant_broken(stage: Stage) -> None:
    """The rows a list cannot be read with, a few in each round: one an item,
    one of the history and so on, since they are in lists of their own."""
    aside = Stage(stage.app, stage.db, stage.port, stage.now)
    plant_state(aside)
    stage.db.rollback()
    kinds: dict[str, list] = {}
    for label, plant in aside.vars["alone"]:
        if label in NO_START:
            continue
        kinds.setdefault(label.split(":")[0] if ":" in label else label.split()[0] if label.startswith("file") else "item", []).append((label, plant))
    rounds = [[one for one in group if one] for group in itertools.zip_longest(*kinds.values())]
    rounds += [[one] for one in aside.vars["alone"] if one[0] in NO_START]
    stage.templates.update(aside.templates)
    (plant_nothing_else if stage.app == "prowlarr" else only_clones)(stage)
    stage.vars["rounds"], stage.vars["broken"] = len(rounds), []
    for label, plant in rounds[stage.round]:
        stage.db.execute("SAVEPOINT one")
        kept = dict(stage.labels), dict(stage.ids), list(stage.disk)
        try:
            plant(stage)
            stage.vars["broken"].append(label)
        except sqlite3.IntegrityError:
            # The database itself does not take it: no case.
            stage.db.execute("ROLLBACK TO one")
            stage.labels, stage.ids, stage.disk = kept
        stage.db.execute("RELEASE one")
    if stage.app != "prowlarr":
        offer_each(stage, [slug for slug, label in stage.labels.items() if slug in stage.ids], aside.vars["template"])


def act_broken(run: Run) -> None:
    broken = run.stage.vars["broken"]
    offered = [("offered releases", "/release", ANSWER, None)] if run.app != "prowlarr" else []
    for look, path, _, items in lists_of(run) + offered:
        own = [b for b in broken if b.lower().startswith(look.rstrip("s").replace(" ", ""))]
        others = [b for b in broken if not re.match("history|blocklist|queue|Indexers|DownloadClients|Notifications", b)]
        what = "; ".join(own or others or broken) or "nothing"
        answers = run.get(path)
        kept = tuple(unusual.said(a) if a.status != 200 else [of_a_release(x) if look.startswith("offered") else x for x in (items(a.body) if items else a.body) or [] if "case" in json.dumps(x)] for a in answers)
        run.note("with a row that cannot be read", f"{look}, with {what}", path, ANSWER, kept)


def events_of(text) -> list[str]:
    """The events of an iCal feed, each on its own, without the moment it was
    written."""
    text = re.sub(r"\r?\n[ \t]", "", text if isinstance(text, str) else "")
    return [re.sub(r"(?m)^DTSTAMP.*\n?", "", e.replace("\r", "")) for e in re.findall(r"BEGIN:VEVENT(.*?)END:VEVENT", text, re.S)]


def without(item: dict, *names: str) -> dict:
    return {k: without(v, *names) if k == "data" and isinstance(v, dict) else v for k, v in item.items() if k not in names}


def lists_of(run: Run) -> list[tuple]:
    """Every page that lists what the scene has planted: `(look, path, rank,
    how to take the list)`."""
    records = lambda b: b.get("records")  # noqa: E731
    now = run.stage.now
    span = f"start={(now - datetime.timedelta(days=500)):%Y-%m-%d}&end={(now + datetime.timedelta(days=500)):%Y-%m-%d}"
    if run.app == "prowlarr":
        return [("indexers", "/indexer", ANSWER, None), ("indexer states", "/indexerstatus", ANSWER, None), ("history", "/history?page=1&pageSize=1000", ANSWER, records), ("applications", "/applications", ANSWER, None), ("statistics", "/indexerstats", ANSWER, lambda b: b.get("indexers"))]
    item, wanted = KINDS[run.app][0], "/wanted/{}?page=1&pageSize=2000&monitored=true"
    out = [("items", f"/{item}", ANSWER, None), ("wanted, missing", wanted.format("missing"), DECISION, records), ("wanted, cutoff", wanted.format("cutoff"), DECISION, records),
           ("calendar", f"/calendar?{span}&unmonitored=true&includeSeries=true&includeArtist=true", DECISION, None), ("calendar, from the first day to the last", "/calendar?start=0001-01-01&end=9999-12-31&unmonitored=true&includeSeries=true&includeArtist=true", DECISION, None),
           ("history", "/history?page=1&pageSize=1000", ANSWER, records), ("blocklist", "/blocklist?page=1&pageSize=1000", ANSWER, records), ("indexers", "/indexer", ANSWER, None), ("download clients", "/downloadclient", ANSWER, None),
           ("notifications", "/notification", ANSWER, None), ("import lists", "/importlist", ANSWER, None), ("tags", "/tag/detail", ANSWER, None), ("quality profiles", "/qualityprofile", ANSWER, None)]
    out.append(("queue", QUEUE, DECISION, lambda b: [of_the_queue(x) for x in b.get("records") or []]))
    if run.app == "lidarr":
        out.append(("albums", "/album", ANSWER, None))
    return out


def look_at_lists(run: Run, when: str = "") -> None:
    for look, path, rank, items in lists_of(run):
        # After the searches there is how long each took.
        timed = ("elapsedTime", "averageResponseTime") if when else ()
        run.split(look + when, path, rank=rank, items=items, clean=lambda x: without(x, *(("id",) if look in ("history", "blocklist") else ()), *timed))
        if look.startswith("wanted"):
            # The order of what both have, by its own default.
            order(run, look + when, path, tuple(a if a.status != 200 else unusual.Answer(a.status, a.headers, a.body.get("records")) for a in run.get(path)))
    if run.app != "prowlarr":
        name = run.app.capitalize()
        for query in ("", "&releaseTypes=digitalRelease", "&releaseTypes=cinemaRelease&releaseTypes=physicalRelease", "&releaseTypes=zz")[:4 if run.app == "radarr" else 1]:
            path = f"/feed/{API[run.app].rsplit('/', 1)[1]}/calendar/{name}.ics?pastDays=500&futureDays=500&unmonitored=true{query}"
            answers = run.pair.ask("GET", path)
            run.split(f"iCal{query}{when}", path, rank=DECISION, answers=answers, items=events_of)


LATER = ", after housekeeping"


def act_state(run: Run) -> None:
    look_at_lists(run)
    health(run, "of the state")
    if run.app == "prowlarr":
        run.split("search", "/search?query=some+show&type=search&limit=1000", clean=of_a_release, key=named)
    else:
        run.split("offered releases", "/release", clean=of_a_release, key=named)
    run.command({"name": "Housekeeping"})
    look_at_lists(run, LATER)
    if run.app != "prowlarr":
        item = KINDS[run.app][0]
        run.command({"name": f"Refresh{item.capitalize()}"}, seconds=200)
        run.split("after the refresh of all", f"/{item}", clean=lambda x: {"status": x.get("status")})
    once_said(run, [(look.removesuffix(LATER), look) for look in {look for look, _ in run.seen} if look.endswith(LATER)])


# ------------------------------------------------------------- scene: queue

QUEUE = "/queue?page=1&pageSize=1000&includeUnknownSeriesItems=true&includeUnknownMovieItems=true&includeUnknownArtistItems=true"
CATEGORY = {"sonarr": "tv", "radarr": "movies", "lidarr": "music"}
# What follows each name in the settings of a client.
MEDIA = {"sonarr": "Tv", "radarr": "Movie", "lidarr": "Music"}
LEVELS = {"sonarr": ["LogOnly", "KeepAndUnmonitor", "KeepAndTag"], "radarr": ["logOnly", "keepAndUnmonitor", "removeAndKeep", "removeAndDelete"], "lidarr": []}


def plant_queue(stage: Stage) -> None:
    """The first round: what is held back, blocklisted and downloaded. The
    others: Clean Library, a level each, and then with lists that are odd."""
    levels = LEVELS[stage.app]
    odd = ["with a list that fails", "with a disabled list", "with an empty list", "with an item without ids", "with an activity that cannot be read"] if levels else []
    stage.vars["rounds"] = 1 + len(levels) + len(odd)
    if stage.round == 0:
        return plant_downloads(stage)
    # The one that can lose the most.
    level, how = [(level, "") for level in levels][stage.round - 1] if stage.round <= len(levels) else (levels[-1], odd[stage.round - 1 - len(levels)])
    plant_lists(stage, level, how)


def offer(stage: Stage, slug: str, title: str, feed: str = "offers", torrent: bool = False, attrs: dict | None = None, name: str | None = None, **parts) -> None:
    if not torrent:
        link = f"http://{name or slug}.feeds/{slug}.nzb"
        parts = {"link": link, "url": link, **parts}
    stage.vars.setdefault("offers", {}).setdefault((feed, torrent), []).append(item_xml(Item("", parts, attrs or {}), name or slug, title, stage.port, torrent))


def plant_downloads(stage: Stage) -> None:
    app, category = stage.app, CATEGORY[stage.app]
    rows = {t: stage.row(t) for t in ("DownloadClients", "Blocklist", "DelayProfiles")}
    indexers = {t: stage.row("Indexers", "Implementation = ?", t) for t in ("Newznab", "Torznab")}
    only_clones(stage)
    settings = {"host": "127.0.0.1", "port": stage.port, "useSsl": False, "urlBase": "sabnzbd", "apiKey": KEY, f"{MEDIA[app][0].lower()}{MEDIA[app][1:]}Category": category, f"recent{MEDIA[app]}Priority": -100, f"older{MEDIA[app]}Priority": -100}
    stage.add("DownloadClients", rows["DownloadClients"], Enable=1, Name="Unusual", Implementation="Sabnzbd", ConfigContract="SabnzbdSettings", Settings=settings, Priority=1, RemoveCompletedDownloads=1, RemoveFailedDownloads=1, Tags=[])
    if app == "lidarr":
        stage.db.execute("UPDATE DelayProfiles SET Items = replace(replace(Items, '\"delay\": 60', '\"delay\": 0'), '\"allowed\": false', '\"allowed\": true')")
        stage.config("autoredownloadfailed", "False")
    else:
        stage.db.execute("UPDATE DelayProfiles SET UsenetDelay = 0, TorrentDelay = 0, EnableUsenet = 1, EnableTorrent = 1")
        stage.config("autoredownloadfailed", "False")
    table = {"sonarr": "Series", "radarr": "Movies", "lidarr": "Artists"}[app]
    # -- held back by a delay, or because no client takes it
    for case, extra in (("one release", []), ("a better one too", ["2160p"]), ("the same from two indexers", ["again"]), ("a torrent, no client for it", ["torrent"]), ("a torrent without a delay, no client for it", ["torrent alone"])):
        slug = clone_item(stage, f"held back: {case}")
        t = tag(stage, slug)
        title = release_title(app, f"Unusual {slug}")
        if "torrent alone" not in extra:
            stage.db.execute(f"UPDATE {table} SET Tags = ? WHERE Id = ?", (json.dumps([t]), stage.ids[slug]))
            long = 60 * 24 * 30 * 24
            changes = {"Items": [{"name": n, "protocol": f"{n}DownloadProtocol", "allowed": True, "delay": long} for n in ("Usenet", "Torrent")]} if app == "lidarr" else {"UsenetDelay": long, "TorrentDelay": long, "EnableUsenet": 1, "EnableTorrent": 1}
            stage.add("DelayProfiles", rows["DelayProfiles"], **{"Order": t, "Tags": [t], "BypassIfHighestQuality": 0, **changes})
        if not {"torrent", "torrent alone"} & set(extra):
            offer(stage, slug, title)
        if "2160p" in extra:
            offer(stage, slug, title.replace("1080p", "2160p").replace("FLAC", "FLAC-24BIT"), name=f"{slug}-2")
        if "again" in extra:
            offer(stage, slug, title, feed="offers-2")
        if {"torrent", "torrent alone"} & set(extra):
            offer(stage, slug, title, feed="torrents", torrent=True)
    # -- on the blocklist: the row, and what the release differs in
    published = "2025-01-10 03:12:05Z"
    # Lidarr writes the name of the protocol, the others its number.
    kind = (lambda n: ("Unknown", "Usenet", "Torrent")[n] + "DownloadProtocol") if app == "lidarr" else int
    mega = 1024 * 1024
    nzbs = [("the same", {}), ("another date, from another indexer", {"PublishedDate": "2025-01-10 03:13:05Z", "Indexer": "zz"}), ("a date 2 minutes off, from another indexer", {"PublishedDate": "2025-01-10 03:14:05Z", "Indexer": "zz"}), ("a date over 2 minutes off, from another indexer", {"PublishedDate": "2025-01-10 03:14:06Z", "Indexer": "zz"}),
            ("another date, from the same indexer", {"PublishedDate": "2025-01-10 03:13:05Z"}), ("no date", {"PublishedDate": None}), ("no date, from another indexer", {"PublishedDate": None, "Indexer": "zz"}), ("no date, no indexer", {"PublishedDate": None, "Indexer": None}),
            ("no date, from another indexer, size 2 MB off", {"PublishedDate": None, "Indexer": "zz", "Size": USUAL_SIZE - 2 * mega}), ("no date, from another indexer, size over 2 MB off", {"PublishedDate": None, "Indexer": "zz", "Size": USUAL_SIZE - 2 * mega - 1}), ("no date, from another indexer, no size", {"PublishedDate": None, "Indexer": "zz", "Size": None}),
            ("as a torrent", {"Protocol": kind(2)}), ("protocol unknown", {"Protocol": kind(0)}), ("title in capitals", "upper"), ("part of the title", "part"), ("of another item", {"other": True}), ("date the first day", {"PublishedDate": "0001-01-01 00:00:00Z"}), ("refused for another reason too", {})]
    torrents = [("the same hash", {"TorrentInfoHash": "{hash}"}), ("the hash in capitals", {"TorrentInfoHash": "{HASH}"}), ("another hash", {"TorrentInfoHash": "f" * 40}), ("no hash", {"TorrentInfoHash": None}), ("no hash on either", {"TorrentInfoHash": None, "bare": True}), ("no hash on either, from another indexer", {"TorrentInfoHash": None, "bare": True, "Indexer": "zz"}), ("hash on the list alone", {"TorrentInfoHash": "{hash}", "bare": True})]
    owner = {"sonarr": "SeriesId", "radarr": "MovieId", "lidarr": "ArtistId"}[app]
    for torrent, cases in ((False, nzbs), (True, torrents)):
        for case, changes in cases:
            slug = clone_item(stage, f"blocklisted {'torrent' if torrent else 'nzb'}: {case}")
            title = release_title(app, f"Unusual {slug}")
            written = {"upper": title.upper(), "part": title[:-4]}.get(changes, title) if isinstance(changes, str) else title
            changes = {} if isinstance(changes, str) else dict(changes)
            digest = f"{int(slug[4:7]):040x}"
            bare, other = changes.pop("bare", False), changes.pop("other", False)
            changes = {k: v.replace("{hash}", digest).replace("{HASH}", digest.upper()) if isinstance(v, str) else v for k, v in changes.items()}
            many = {"sonarr": {"EpisodeIds": [stage.ids.get(f"{slug}-1")]}, "lidarr": {"AlbumIds": [stage.ids.get(f"{slug}-album")]}}.get(app, {})
            stage.add("Blocklist", rows["Blocklist"], **{owner: NOWHERE if other else stage.ids[slug], **many, "SourceTitle": written, "Date": stage.date(days=1), "PublishedDate": published, "Size": USUAL_SIZE, "Protocol": kind(2 if torrent else 1), "Indexer": "torrents" if torrent else "offers", "TorrentInfoHash": None, **changes})
            if "another reason" in case:
                title = title.replace("2018", "2001").replace("1080p.WEB-DL", "CAM").replace("DDP5.1.H.264", "Hardcoded.HC.KORSUB")
                stage.db.execute("UPDATE Blocklist SET SourceTitle = ? WHERE Id = (SELECT max(Id) FROM Blocklist)", (title,))
            offer(stage, slug, title, feed="torrents" if torrent else "offers", torrent=torrent, attrs={"infohash": None if bare else digest} if torrent else {})
    # -- downloaded: what the finished download holds
    done: list[tuple[str, str]] = []

    def finished(label: str, how: str = "complete", grabbed: bool = True, title: str | None = None, **kwargs) -> tuple[Home, str, str]:
        h = Home(stage, f"download: {label}", **kwargs)
        release = title.replace("{}", h.slug) if title else release_title(app, h.title)
        folder = f"/downloads/complete/{category}/{release}"
        if grabbed:
            offer(stage, h.slug, release)
        done.append((release, how, grabbed))
        return h.folder(), folder, h.name(1) if app == "lidarr" else f"{release}.{h.ext}"

    h, at, name = finished("as usual")
    h.file(f"{at}/{name}")
    finished("an empty folder")
    finished("the folder missing", "gone")
    h, at, name = finished("a sample alone")
    h.file(f"{at}/sample/sample-{name}")
    h, at, name = finished("a file of 0 bytes")
    h.file(f"{at}/{name}", b"")
    h, at, name = finished("two of a kind")
    h.file(f"{at}/{name}").file(f"{at}/again-{name}")
    h, at, name = finished("a name that says nothing")
    h.file(f"{at}/abcdef0123456789.{h.ext}")
    h, at, name = finished("a name of another item")
    h.file(f"{at}/{release_title(app, 'Another case000x')}.{h.ext}")
    h, at, name = finished("a file in folders")
    h.file(f"{at}/one/two/{name}")
    for case, more in (("a program", "setup.exe"), ("a shortcut", "x.lnk"), ("a script", "x.ps1"), ("an archive", "x.rar"), ("an archive in parts", "x.r00"), ("a disc image", "x.iso"), ("text", "x.nfo"), ("subtitles", None), ("a hidden file", ".x"), ("what a client has not finished", "x.!qb")):
        for alone in (False, True):
            h, at, name = finished(f"{case} {'alone' if alone else 'beside it'}")
            h.file(f"{at}/{more or name.rsplit('.', 1)[0] + '.en.srt'}", b"zz")
            if not alone:
                h.file(f"{at}/{name}")
    h, at, name = finished("a file that cannot be read")
    h.file(f"{at}/{name}").mode(f"{at}/{name}", 0)
    h, at, name = finished("a folder that cannot be read")
    h.file(f"{at}/{name}").mode(at, 0)
    h, at, name = finished("a link to the file")
    h.file(f"{h.away}/{name}").link(f"{at}/{name}", f"{h.away}/{name}")
    h, at, name = finished("a broken link")
    h.link(f"{at}/{name}", "/downloads/nowhere")
    h, at, name = finished("the item's folder missing")
    h.file(f"{at}/{name}")
    stage.disk.remove(("dir", h.at("")))
    h, at, name = finished("the root folder missing", path="/downloads/roots/missing/Unusual {}")
    h.file(f"{at}/{name}")
    stage.disk.remove(("dir", h.at("")))
    better = {"Quality": {"quality": {"lidarr": 21}.get(app, 19), "revision": {"version": 1, "real": 0, "isRepack": False}}}
    for case, changes in (("one of the same quality is there", {}), ("a better one is there", better)):
        h, at, name = finished(case)
        h.file(f"{at}/{name}").file().known(**changes)
    h, at, name = finished("failed", "fail")
    finished("still going", "")
    h, at, name = finished("not grabbed here", grabbed=False)
    h.file(f"{at}/{name}")
    h, at, name = finished("not grabbed here, of an item it has not", grabbed=False, title=release_title(app, "Stranger {}"))
    h.file(f"{at}/{name}")
    h, at, name = finished("not grabbed here, a title that says nothing", grabbed=False, title="{}")
    h.file(f"{at}/{name}")
    h, at, name = finished("not grabbed here, failed", "fail", grabbed=False)
    stage.vars["done"] = done
    for (feed, torrent), xml in stage.vars["offers"].items():
        for at in range(0, len(xml), 90):
            page = f"{feed}{f'-page{at // 90}' if at else ''}"
            stage.feeds[page] = feed_xml("".join(xml[at:at + 90]))
            base = indexers["Torznab" if torrent else "Newznab"]
            stage.add("Indexers", base, Name=feed if not at else page, Settings={**json.loads(base["Settings"]), "baseUrl": f"http://{page}.feeds", "apiPath": "/api", "apiKey": KEY}, Tags=[], DownloadClientId=0, Priority=25, EnableRss=1, EnableAutomaticSearch=0, EnableInteractiveSearch=0)


def plant_lists(stage: Stage, level: str, how: str) -> None:
    """Items the lists name by one id or another, or do not."""
    app = stage.app
    base = stage.row("ImportLists")
    only_clones(stage)
    sonarr = app == "sonarr"
    known, item = ("tvdb", "show") if sonarr else ("tmdb", "movie")
    listed: list[dict] = []

    def one(label: str, ids: dict | None, changes: dict | None = None) -> str:
        h = Home(stage, f"clean library: {label}", changes={**({"TmdbId": 700000 + len(stage.labels)} if sonarr else {}), **(changes or {})}).file().known()
        if ids is not None:
            number = str(900000 + len(stage.labels))
            listed.append({"status": "plantowatch", item: {"title": h.title, "year": 2021, "ids": {k: number if v == "own" else v for k, v in ids.items()}}})
        return h.slug

    one("in the list", {known: "own", "simkl": 1})
    one("in the list by IMDb id", {known: "1", "tmdb": "1", "imdb": "tt7654321"}, {"ImdbId": "tt7654321"})
    one("in the list by IMDb id, in capitals", {known: "2", "tmdb": "2", "imdb": "TT7654322"}, {"ImdbId": "tt7654322"})
    one("not in the list", None)
    one("not in the list, not monitored", None, {"Monitored": 0})
    one("not in the list, IMDb id empty", None, {"ImdbId": ""})
    t = stage.add("Tags", {}, Label="cleaned")
    one("not in the list, with the tag", None, {"Tags": [t]})
    # Not to be added: on the exclusions, twice, without an id.
    if sonarr:
        one("not in the list, no TMDB id", None, {"TmdbId": 0})
        stage.add("ImportListExclusions", {}, TvdbId=5, Title="Excluded")
    else:
        stage.add("ImportExclusions", {}, TmdbId=5, MovieTitle="Excluded", MovieYear=2000)
    listed.append({"status": "plantowatch", item: {"title": "Excluded", "ids": {known: "5", "tmdb": "5"}}})
    if how == "with an item without ids":
        listed.append({"status": "plantowatch", item: {"title": "Nobody", "ids": {}}})
    stage.config("listsynclevel", level)
    stage.config("listsynctag", str(t))

    def add(name: str, items: list[dict] | None, on: int = 1) -> None:
        if items is not None:
            stage.feeds[name] = json.dumps({f"{item}s": items})
            if how != "with an activity that cannot be read":
                stage.feeds[f"{name}/sync/activities"] = json.dumps({kind: {"all": "2026-11-01T10:00:00Z"} for kind in ("tv_shows", "anime", "movies")})
        settings = {"listType": 1, "showType" if sonarr else "movieType": 0, "baseUrl": f"http://{name}.feeds", "accessToken": "zz", "refreshToken": "", "expires": "2099-01-01T00:00:00Z", "authUser": "zz", "signIn": "startOAuth", **({} if sonarr else {"listType": 1})}
        new = stage.add("ImportLists", base, Name=name, Implementation="SimklUserImport", ConfigContract="SimklUserSettings", Settings=settings, RootFolderPath=ROOT[app], QualityProfileId=1, Tags=[], **{"EnableAutomaticAdd" if sonarr else "EnableAuto": on, **({} if sonarr else {"Enabled": on})})
        if sonarr:
            stage.add("ImportListStatus", {}, ProviderId=new, EscalationLevel=0, HasRemovedItemSinceLastClean=1)

    add("list", [] if how == "with an empty list" else listed)
    if how == "with a list that fails":
        add("absent", None)
    elif how == "with a disabled list":
        add("absent", None, on=0)
    stage.vars["what"] = f"{level} {how}".strip()


def of_the_queue(item: dict) -> dict:
    """An entry of the queue or of the history without what is made up."""
    gone = ("id", "downloadId", "added", "estimatedCompletionTime", "date", "timeleft", "sizeleft", "seriesId", "movieId", "artistId", "albumId", "episodeId", "trackId", "trackFileId")
    data = item.get("data")
    if isinstance(data, dict):
        item = {**item, "data": {k: v for k, v in data.items() if k not in ("age", "ageHours", "ageMinutes", "nzbInfoUrl", "guid", "downloadUrl", "fileId")}}
    return {k: v for k, v in item.items() if k not in gone}


def on_mock(i: int, path: str) -> None:
    with contextlib.suppress(urllib.error.HTTPError):
        urllib.request.build_opener(urllib.request.ProxyHandler({})).open(urllib.request.Request(f"http://127.0.0.1:{(MOCK, SECOND_MOCK)[i]}{path}", data=b""), timeout=10).close()


def act_queue(run: Run) -> None:
    app, item = run.app, KINDS[run.app][0]
    if run.stage.round:
        what = run.stage.vars["what"]
        run.command({"name": "ImportListSync"})
        run.settle()
        run.split(f"library after the lists, {what}", f"/{item}", clean=lambda x: {k: x.get(k) for k in ("monitored", "tags", "hasFile")})
        others = [sorted(str(x.get("tvdbId") or x.get("tmdbId")) for x in a.body if "case" not in json.dumps(x)) if a.status == 200 else unusual.said(a) for a in run.get(f"/{item}")]
        run.note(f"library after the lists, {what}", "what was added", f"/{item}", DECISION, tuple(others))
        run.disk(f"files after the lists, {what}")
        return
    run.split("release on the blocklist", "/release", clean=of_a_release, key=named)
    run.command({"name": "RssSync"})
    run.settle()
    # Those that no application asked for.
    for title, _, grabbed in run.stage.vars["done"]:
        if not grabbed:
            for i in (0, 1):
                on_mock(i, f"/sabnzbd/api?mode=addurl&apikey={KEY}&cat={CATEGORY[app]}&name={urllib.parse.quote(f'http://x/{title}.nzb')}")

    def queue(look: str) -> None:
        run.command({"name": "RefreshMonitoredDownloads"})
        run.settle()
        run.split(look, QUEUE, clean=of_the_queue, items=lambda b: b.get("records"))

    queue("queue, after the RSS sync")
    for title, how, _ in run.stage.vars["done"]:
        for i in (0, 1) if how else ():
            quoted = urllib.parse.quote(title)
            on_mock(i, f"/mock/sabnzbd/{'fail' if how == 'fail' else 'complete'}?title={quoted}&clip=none")
            if how == "gone":
                on_mock(i, f"/mock/fs/remove?path={urllib.parse.quote(f'/downloads/complete/{CATEGORY[app]}/{title}')}")
    queue("queue, after the downloads")
    run.command({"name": "ProcessMonitoredDownloads"})
    queue("queue, at the end")
    run.split("history, after the downloads", "/history?page=1&pageSize=1000", clean=of_the_queue, items=lambda b: b.get("records"))
    run.split("blocklist, after the downloads", "/blocklist?page=1&pageSize=1000", clean=of_the_queue, items=lambda b: b.get("records"))
    for slug, label in run.stage.labels.items():
        if label.startswith("download: "):
            items_of(run, slug, "files after the downloads", label)
    run.disk("disk, after the downloads")
    health(run, "after the downloads")
    # Removed by hand: from the queue alone, and on the blocklist too.
    for case, more in (("held back: one release", "blocklist=false"), ("held back: the same from two indexers", "blocklist=true"), ("download: an empty folder", "blocklist=false"), ("download: an archive alone", "blocklist=true")):
        slug, answers = run.slugs[case][0], []
        for i, answer in enumerate(run.get(QUEUE)):
            found = [x["id"] for x in answer.body.get("records", []) if slug in json.dumps(x)] if answer.status == 200 else []
            answers.append([run.pair.one(i, "DELETE", f"{run.api}/queue/{x}?removeFromClient=true&{more}").status for x in found[:1]])
        run.note("removal from the queue", case, "/queue/N", ANSWER, tuple(answers))
    queue("queue, after the removals")
    run.split("blocklist, after the removals", "/blocklist?page=1&pageSize=1000", clean=of_the_queue, items=lambda b: b.get("records"))
    run.disk("disk, after the removals")
    once_said(run, [("queue, after the RSS sync", "queue, after the downloads"), ("queue, after the downloads", "queue, at the end"), ("queue, at the end", "queue, after the removals"), ("blocklist, after the downloads", "blocklist, after the removals"), ("disk, after the downloads", "disk, after the removals")])


def once_said(run: Run, pairs: list[tuple[str, str]]) -> None:
    """A difference that a later look only repeats is said once."""
    for before, after in reversed(pairs):
        for (look, label), seen in list(run.seen.items()):
            if look == after and (one := run.seen.get((before, label))) and one.values[0] != one.values[1]:
                del run.seen[(look, label)]


SCENES = {"releases": (plant_releases, act_releases, APPS), "formats": (plant_formats, act_formats, APPS[:3]),
          "library": (plant_library, act_library, APPS[:3]), "files": (plant_files, act_files, APPS[:3]),
          "state": (plant_state, act_state, APPS), "broken": (plant_broken, act_broken, APPS), "queue": (plant_queue, act_queue, APPS[:3])}


# --------------------------------------------------------------- the servers

# What goes before each side's command: its own disks, and root without the
# right to read what is closed to it, so that a folder can be unreadable.
CONFINED = """for d in %s; do mount --bind "$0/$d" "/$d" || exit 1; done
exec setpriv --bounding-set=-dac_override,-dac_read_search --inh-caps=-dac_override,-dac_read_search -- "$@"
""" % " ".join(DISKS)


class Servers(unusual.Servers):
    """Both sides on the same planted data, each with its own disks and mock."""

    def planted(self, scene: str, port: int, now: datetime.datetime, part: int) -> tuple[Stage, Path]:
        """The database of a scene for the side whose mock has that port."""
        db = self.out / f"planted-{port}.db"
        shutil.copyfile(REPO / "tests/fixtures" / self.app / f"{self.app}.db", db)
        self.tasks(db)
        load_script("confine-to-mock").confine(db, port, self.app)
        connection = sqlite3.connect(db)
        stage = Stage(self.app, connection, port, now)
        stage.round = part
        SCENES[scene][0](stage)
        connection.commit()
        connection.close()
        return stage, db

    def wrap(self, i: int) -> tuple[str, ...]:
        return ("unshare", "-m", "sh", "-c", CONFINED, str(self.roots[i]))

    def begin(self, scene: str, now: datetime.datetime, part: int) -> tuple[tuple, Stage]:
        self.stop()
        self.starts += 1
        self.roots = tuple(self.out / f"disks-{i}" for i in (1, 2))
        for root in self.roots:
            shutil.rmtree(root, ignore_errors=True)
            for name in DISKS:
                (root / name).mkdir(parents=True)
                (root / name / MARKER).touch()
                Path("/", name).mkdir(exist_ok=True)
        stage, first = self.planted(scene, MOCK, now, part)
        second = self.planted(scene, SECOND_MOCK, now, part)[1]
        port = self.checks.original_port(self.app, audit=True)
        ours = self.checks.UNARR_PORTS[self.app]
        self.failed: set[int] = set()
        with self.may_fail(0):
            self.running.append(self.original_on(port, first, 0))
        if self.against == "original":
            with self.may_fail(1):
                self.running.append(self.original_on(ours, second, 1))
        else:
            self.running.append(self.checks.Process(
                [*self.wrap(1), sys.executable, "-I", str(SCRIPTS / "mock-servarr.py"), "--listen", f"127.0.0.1:{SECOND_MOCK}", "--fixtures", str(REPO / "tests/fixtures"),
                 "--log", str(self.out / "second-mock.jsonl"), "--tls-cert", str(self.cache / "mock-tls.crt"), "--tls-key", str(self.cache / "mock-tls.key")],
                self.out / "second-mock.log"))
            with self.may_fail(1):
                self.running.append(self.checks.start_unarrd(self.unarrd, self.out / "unarr", self.out / "unarrd.log", (self.app,),
                                                             lambda app, db: shutil.copyfile(second, db), wrap=self.wrap(1)))
        if self.failed:
            return (unusual.Side("original", port), unusual.Side("unarr", ours, SECOND_MOCK)), stage
        for root in self.roots:
            lay(root, stage.disk)
        for mock in (MOCK, SECOND_MOCK):
            for name, body in stage.feeds.items():
                text = unusual.moved(body.encode(), MOCK, mock)
                urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                    f"http://127.0.0.1:{mock}/mock/feeds?name={urllib.parse.quote(name)}", data=text, timeout=10).close()
        return (unusual.Side("original", port), unusual.Side("unarr", ours, SECOND_MOCK)), stage

    @contextlib.contextmanager
    def may_fail(self, i: int):
        """A side that does not start is a finding, where it is the data."""
        try:
            yield
        except SystemExit as e:
            log(f"{self.app}: {'the original' if i == 0 else 'the other side'} did not start: {str(e)[:200]}")
            self.failed.add(i)

    @property
    def cache(self) -> Path:
        return Path(os.environ.get("UNARR_CACHE") or REPO / ".cache" / self.app)

    def original_on(self, port: int, db: Path, i: int):
        """An original on a planted database, which takes the fixture's place
        just before it starts (GOLDEN_SETUP)."""
        setup = self.out / f"plant-{port}.sh"
        setup.write_text(f"exec cp {shlex.quote(str(db))} \"$1/$2\"\n")
        cache = None
        if i:
            # The same binary, another working folder.
            cache = self.out / "second"
            cache.mkdir(parents=True, exist_ok=True)
            for name in (self.app.capitalize(), "Indexers"):
                if (self.cache / name).exists() and not (cache / name).exists():
                    (cache / name).symlink_to(self.cache / name)
        return self.checks.start_original(self.app, port, self.out / f"original-{port}.log", cache=cache, wrap=self.wrap(i),
                                          extra={"MOCK_PORT": str(SECOND_MOCK if i else MOCK), "GOLDEN_SETUP": str(setup)})


def compare(app: str, args, out: Path) -> dict:
    began = time.monotonic()
    audit = load_script("http-audit")
    now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
    since = (now - datetime.timedelta(minutes=1)).strftime("%Y-%m-%dT%H:%M:%S")
    servers = Servers(app, args.against, args.unarrd, out)
    problems: list[str] = []
    known = unusual.known_entries("data")
    found: list = []
    cases = requests = 0
    unused = [e for e in known if e["app"] in ("*", app)]

    def ended(*_) -> None:
        servers.stop()
        os._exit(143)

    signal.signal(signal.SIGTERM, ended)

    def once(scene: str, parts: set[int] | None = None) -> tuple[dict[int, list], int, int]:
        """The differences of each start of a scene, or of those starts alone."""
        found: dict[int, list] = {}
        cases = sent = part = 0
        rounds = 1
        while part < rounds:
            if parts is None or part in parts:
                sides, stage = servers.begin(scene, now, part)
                rounds = stage.vars.get("rounds", 1)
                run = Run(app, unusual.Pair(sides, since, audit), stage, servers.roots, problems)
                if servers.failed:
                    run.note("the application starts", "; ".join(stage.vars.get("broken", [scene])), "", ANSWER, tuple("no" if i in servers.failed else "yes" for i in (0, 1)))
                else:
                    SCENES[scene][1](run)
                if args.keep:
                    log(f"{app}, {scene}: original on {sides[0].port}, the other on {sides[1].port}, disks in {out}; Ctrl-C to stop")
                    signal.pause()
                found[part] = differences_of(list(run.seen.values()))
                cases, sent = cases + len(run.seen), sent + sides[0].sent
            else:
                rounds = max(parts) + 1
            part += 1
        return found, cases, sent

    try:
        for scene, (_, _, apps) in SCENES.items():
            if app not in apps or args.only and scene not in args.only:
                continue
            t = time.monotonic()
            first, count, sent = once(scene)
            cases, requests = cases + count, requests + sent
            for differences in first.values():
                unusual.apply_known(known, app, differences)
            again = {part for part, differences in first.items() if any(not d.known for d in differences)}
            second = once(scene, again)[0] if again else {}
            differences = [d for part, ds in first.items() for d in (repeated(ds, second[part]) if part in second else ds)]
            log(f"{app}: {scene}: {count} cases, {len(differences)} differ, {time.monotonic() - t:.0f} s")
            left = unusual.apply_known(known, app, differences)
            unused = [e for e in unused if e in left]
            found += differences
    finally:
        servers.stop()
    return {"app": app, "seconds": round(time.monotonic() - began), "requests": requests, "starts": servers.starts, "cases": cases,
            "problems": sorted(set(problems)), "groups": unusual.grouped(found),
            "each": [{"look": d.case.route, "case": d.case.name, "field": d.case.field, "original": d.original, "unarr": d.unarr, "rank": d.rank, "known": d.known} for d in found],
            "differences": sum(not d.known for d in found), "known": sum(bool(d.known) for d in found), "unused": [] if args.only else unused}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--app", choices=APPS, action="append", help="one application (default: the four)")
    parser.add_argument("--against", choices=["unarr", "original"], default="unarr",
                        help="original: the original against itself, which must report nothing")
    parser.add_argument("--unarrd", type=Path, default=REPO / "target/debug/unarrd")
    parser.add_argument("--out", type=Path, default=REPO / ".cache/compare-unusual-data")
    parser.add_argument("--only", action="append", choices=list(SCENES), help="only this scene")
    parser.add_argument("--keep", action="store_true", help="after the first scene leave both servers running, to repeat a request by hand")
    parser.add_argument("--network", action="store_true", help="where user namespaces are off: the mock alone keeps the servers in")
    args = parser.parse_args()
    args.unarrd, args.out = args.unarrd.resolve(), args.out.resolve()
    apps = args.app or APPS
    originals = load_script("compare-originals")
    unusual.require_built(parser, args, apps, originals)
    if not args.network:
        originals.isolate()
    ffprobe = REPO / ".cache/sonarr/Sonarr/ffprobe"
    if ffprobe.is_file():
        # The originals' own: another version names a codec otherwise.
        os.environ.setdefault("UNARR_FFPROBE", str(ffprobe))
    return unusual.report_all(apps, args, compare, title="Unusual data", ranks=RANKS)


if __name__ == "__main__":
    sys.exit(main())
