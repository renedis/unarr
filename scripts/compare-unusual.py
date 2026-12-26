#!/usr/bin/env python3
"""Send the same unusual requests to an original and to Unarr, list what differs.

    make compare-unusual                 # the four applications
    make compare-unusual APP=sonarr      # one
    scripts/compare-unusual.py --app sonarr --against original   # the check of the check

For each application it starts the pinned original (``scripts/<app>-fixture.sh
shell``) and ``unarrd``, each on its own fresh copy of the fixture, both with
the mock as their only way out and, where the system allows it, in a network
namespace with nothing but the loopback. It then sends both:

- reads: each GET route with its parameters altered one at a time;
- saves: each settings page and each kind of resource with one field altered,
  as a PUT and, where one can be created, as a POST; bodies that are not the
  object expected; DELETE of ids that do not exist.

It compares the status, the media type, the body without what is volatile (the
other headers are ``http-audit.py``'s work) and, after a save, what a GET
reads back. Then it puts the saved value back and checks that it is back; when
it cannot, both sides start again from a fresh copy before the next case of
that resource. A new difference is asked for twice and counts when it repeats.

``compare-unusual-known.json`` lists the differences that are wanted, with the
reason. Anything else makes the exit status 1. The report, grouped by cause,
goes to ``.cache/compare-unusual/<app>/report.md`` and ``report.json``; each
group's request is there too, as a curl command.

Never sent: what stops the server, what locks its user out, and what takes
the mock away as the proxy (``NOT_ALTERED``).
"""

from __future__ import annotations

import argparse
import datetime
import fnmatch
import http.client
import importlib.util
import json
import os
import re
import shlex
import shutil
import signal
import sqlite3
import sys
import threading
import time
import urllib.parse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parent
KNOWN = SCRIPTS / "compare-unusual-known.json"
APPS = ("sonarr", "radarr", "lidarr", "prowlarr")
API = {"sonarr": "/api/v3", "radarr": "/api/v3", "lidarr": "/api/v1", "prowlarr": "/api/v1"}
THREADS = 8

# Fields of the settings pages never altered: they lock the user out, move the
# server, or take away the mock as its way out.
NOT_ALTERED = {
    "port", "sslPort", "bindAddress", "urlBase", "apiKey", "enableSsl", "allowedHosts", "trustedNetworks",
    "authenticationMethod", "authenticationRequired", "username", "password", "passwordConfirmation",
    "sslCertPath", "sslCertPassword", "sslKeyPath", "launchBrowser",
    "proxyEnabled", "proxyType", "proxyHostname", "proxyPort", "proxyBypassFilter", "proxyBypassLocalAddresses",
    "oidcAuthority", "oidcClientId", "oidcClientSecret", "oidcScopes", "oidcUserIdentifier",
}
# What the server computes: altered whole, not field by field.
COMPUTED = {
    "statistics", "images", "ratings", "links", "alternateTitles", "originalLanguage", "movieFile", "episodeFile",
    "collection", "nextAlbum", "lastAlbum", "artist", "series", "media", "releases", "members", "capabilities",
    "presets", "infoLink", "mediaInfo", "unmappedFolders", "movies", "selectOptions", "indexerUrls", "legacyUrls",
}
# Values that change between two answers of the same server, or once a refresh ends.
VOLATILE = {"traceId", "stackTrace", "freeSpace", "totalSpace", "duration", "lastDuration", "ratings", "publishDate", "age", "ageHours", "ageMinutes"}
# The switches that make a save contact the provider's server.
SWITCHES = {"enable", "enableRss", "enableAutomaticSearch", "enableInteractiveSearch", "enabled", "enableAuto",
            "enableAutomaticAdd"}

# Reads left out: the hub, files, pages, and the routes that only fail.
NOT_READ = re.compile(r"/signalr|panic|/mediacover|/log/file/.+|/system/backup|/login|^/api$|/initialize|/feed/|"
                      r"^/(api/v\d/?)?$|/api/v\d/api$|/ping|/content/", re.I)
# Reads that make the server search or fetch: last, and one at a time for each
# indexer, since each leaves something behind (an indexer set aside).
ACTING = re.compile(r"/release$|/search$|/newznab$|/download$|/api$", re.I)
# Answers that say what each server did or is, not what the library holds:
# compared by status alone, unless they are errors.
OWN_CONTENT = re.compile(r"/(log|log/file.*|command|command/\{id\}|system/status|system/task.*|system/routes.*|update|health|"
                         r"diskspace)$", re.I)
PAGING = {"page": "1", "pageSize": "10", "sortKey": "id", "sortDirection": "ascending"}

# Resources that act on each other share a lane: their cases never overlap.
LANES = {"customformat": "qualityprofile", "album": "library", "artist": "library", "series": "library",
         "episode": "library", "episodefile": "library", "movie": "library", "moviefile": "library",
         "collection": "library", "trackfile": "library", "config/naming": "library", "config/mediamanagement": "library",
         # Radarr: the availability delay is part of what a movie answers.
         "config/indexer": "library"}
# Lanes that run before the others, a set at a time: how certificates are
# checked is on the host's page, and with a quality that is none in the
# database the originals cannot read the library or the settings.
FIRST = ({"config/host"}, {"qualitydefinition"}, {"qualityprofile", "delayprofile", "releaseprofile", "autotagging", "customfilter",
                                                 "metadataprofile", "notification", "metadata", "downloadclient"})


def phase(lane: str) -> int:
    return next((i for i, lanes in enumerate(FIRST) if lane in lanes), len(FIRST))


# A save here starts a refresh: its answer is of before or during it, so only
# what is read once it has ended is compared.
LIBRARY = {"series", "movie", "artist", "album"}
# A new album brings its artist: what a POST may leave, in the order it is deleted.
CREATES = {"album": ("artist", "album")}
# The recorded bodies that create one, where the fixture has none to copy or
# the metadata must be the mock's.
SEEDS = {"series": "series-add-breaking-bad", "movie": "movie-add", "artist": "artist-add", "album": "album-add",
         "exclusions": "exclusion-create"}
# Not saved here: a stub, what has no id of its own, and what is an action.
NOT_SAVED = {"languageprofile", "config/development", "command", "system/backup", "delayprofile/reorder"}
# A secret is answered as this, and saved as this it stays what it was: the
# usual body gives one of its own, so that putting it back does put it back.
MASK = "********"
SECRET = "unusual-secret"
REMOVED = object()
# The mock's port; an original compared with itself has two.
MOCK, SECOND_MOCK = 18989, 18999


def load_script(name: str):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def log(*a) -> None:
    print("[unusual]", *a, file=sys.stderr, flush=True)


# ---------------------------------------------------------------- alterations

# The classes a value of each type is taken from, after "removed", "null" and
# "empty text", which every field gets: `(case, value)`. What a limit adds is
# in `limits_of`, what an enum adds in `value_alterations`.
INT_MAX = 2**31 - 1
CLASSES = {
    "boolean": [("text for a boolean", "zz"), ("number for a boolean", 1)],
    "number": [("text for a number", "zz"), ("boolean for a number", True), ("number 0", 0), ("number -1", -1),
               ("largest number", INT_MAX), ("number too large", INT_MAX + 1)],
    # An enum is a text here: "zz" is its unknown name, 1 its number.
    "text": [("unknown text", "zz"), ("number for a text", 1), ("boolean for a text", True), ("only spaces", "   ")],
    "list": [("text for a list", "zz"), ("object for a list", {}), ("empty list", [])],
    "object": [("text for an object", "zz"), ("list for an object", []), ("empty object", {})],
    "null": [("unknown text", "zz"), ("number for a text", 1)],
}
# The enums that are saved, by field: names that are valid wherever the field
# is. The options of a provider's field come with it (`selectOptions`).
ENUMS = {
    "certificateValidation": ("enabled", "disabled"), "updateMechanism": ("builtIn", "script"),
    "downloadPropersAndRepacks": ("preferAndUpgrade", "doNotUpgrade", "doNotPrefer"), "fileDate": ("none",),
    "rescanAfterRefresh": ("always", "afterManual", "never"), "episodeTitleRequired": ("always", "bulkSeasonReleases", "never"),
    "preferredProtocol": ("usenet", "torrent"), "seriesType": ("standard", "daily", "anime"), "monitorNewItems": ("all", "none"),
    "shouldMonitor": ("none",), "listSyncLevel": ("disabled", "logOnly", "keepAndUnmonitor"),
    "minimumAvailability": ("announced", "inCinemas", "released"), "monitor": ("movieOnly", "movieAndCollection", "none"),
    "colonReplacementFormat": ("delete", "dash", "spaceDash"), "movieRuntimeFormat": ("hoursMinutes", "minutes"),
    "defaultMonitorOption": ("all", "future", "none"), "defaultNewItemMonitorOption": ("all", "none"),
    "writeAudioTags": ("no", "newFiles", "allFiles"), "allowFingerprinting": ("never", "newFiles", "allFiles"),
    "syncLevel": ("disabled",),
}
NO_MEMBER = 99
UNKNOWN_ID = 99999
LIMITS = [  # what the originals' validators say, and the limit as `(valid, not valid)`
    (re.compile(r"between '?(-?\d+)'? and '?(-?\d+)"), lambda low, high: [(low, low - 1), (high, high + 1)]),
    (re.compile(r"greater than or equal to '?(-?\d+)"), lambda n: [(n, n - 1)]),
    (re.compile(r"greater than '?(-?\d+)"), lambda n: [(n + 1, n)]),
    (re.compile(r"less than or equal to '?(-?\d+)"), lambda n: [(n, n + 1)]),
    (re.compile(r"less than '?(-?\d+)"), lambda n: [(n - 1, n)]),
]


def limits_of(body) -> list[tuple[str, int]]:
    """The cases at the limits a refusal names: each limit and its neighbour
    on the wrong side. Taken from the original's own words, they are those of
    the pinned version."""
    out: list[tuple[str, int]] = []
    for error in body if isinstance(body, list) else []:
        for pattern, pairs in LIMITS:
            found = pattern.search(str(error.get("errorMessage"))) if isinstance(error, dict) else None
            if found:
                for valid, wrong in pairs(*map(int, found.groups())):
                    out += [(f"at the limit {valid}", valid), (f"past the limit {wrong}", wrong)]
                break
    return out


def value_alterations(value, name: str = "", options=()) -> list[tuple[str, object]]:
    """The ways one field's value is altered: `(case, value)`; its name and its
    options tell an enum."""
    out: list[tuple[str, object]] = [("removed", REMOVED)]
    if value is not None:
        out.append(("null", None))
    if isinstance(value, bool):
        out += [*CLASSES["boolean"], ("boolean as text", str(not value).lower())]
    elif isinstance(value, (int, float)):
        out += [*CLASSES["number"], ("number as text", str(value + 1)), ("fraction", int(value) + 0.5)]
    elif isinstance(value, str):
        out += [*CLASSES["text"], *([("spaces around", f" {value} ")] if value.strip() else [])]
    elif isinstance(value, list):
        out += CLASSES["list"]
        if name == "tags" or value and all(type(v) is int for v in value):
            some = value[0] if value else 1
            out += [("unknown id in a list", [*value, UNKNOWN_ID]), ("the same id twice", [some, some])]
    else:
        out += CLASSES["object" if isinstance(value, dict) else "null"]
    names = ENUMS.get(name, ()) if isinstance(value, str) else ()
    valid = [o.get("value") for o in options or ()] if type(value) is int else names
    if valid:
        out += [("another valid name", v) for v in valid if v != value][:1] + [("number of no member", NO_MEMBER)]
        out += [("valid name in other case", value.upper())] if names else []
    out.append(("empty text", ""))
    return [(case, new) for case, new in out if new is REMOVED or type(new) is not type(value) or new != value]


def other_value(value):
    """Another value of the same type, to see whether a field was read."""
    if isinstance(value, bool):
        return not value
    if isinstance(value, (int, float)):
        return value + 1
    return value


def field_paths(body, path: tuple = (), deep: bool = True) -> list[tuple]:
    """Where the fields of a body are. A list stands for its first element,
    except a provider's `fields`, each of which is a field of its own."""
    out = []
    for key, value in body.items():
        here = (*path, key)
        if not path and (key in NOT_ALTERED or key == "id"):
            continue
        # Not kept: it starts a search of every indexer, half a minute a case.
        if path[-1:] == ("addOptions",) and key.startswith("searchFor"):
            continue
        out.append(here)
        if key == "fields" and isinstance(value, list):
            for i, entry in enumerate(value):
                out.append((*here, i, "value"))
            if value:
                out.append((*here, 0, "name"))
        elif not deep or key in COMPUTED:
            continue
        elif isinstance(value, dict):
            out += field_paths(value, here)
        elif isinstance(value, list) and value and isinstance(value[0], dict):
            out += field_paths(value[0], (*here, 0))
    return out


def at(body, path: tuple):
    for step in path:
        body = body.get(step) if isinstance(body, dict) else body[step]
    return body


def path_name(body, path: tuple) -> str:
    """`fields.host` for `fields[3].value`; the other lists lose the index."""
    if len(path) > 2 and path[-1] == "value" and path[-3] == "fields":
        entry = at(body, path[:-1])
        return ".".join([*(str(p) for p in path[:-2] if not isinstance(p, int)), str(entry.get("name"))])
    return ".".join(str(p) for p in path if not isinstance(p, int))


def altered(body, path: tuple, new, rename: str | None = None):
    """A copy of the body with the field at `path` changed, removed or renamed."""
    copy = json.loads(json.dumps(body))
    parent = at(copy, path[:-1])
    key = path[-1]
    if rename is not None:
        parent = dict((rename, new) if k == key else (k, v) for k, v in parent.items())
        if len(path) == 1:
            return parent
        at(copy, path[:-2])[path[-2]] = parent
    elif new is REMOVED:
        parent.pop(key, None)
    else:
        parent[key] = new
    return copy


@dataclass
class Case:
    name: str
    method: str
    path: str  # what is sent
    route: str  # what it is reported as
    field: str = ""
    body: bytes | None = None
    sent: object = REMOVED  # the field's altered value
    at: tuple = ()  # where the field is


def body_cases(method: str, path: str, route: str, body: dict, deep: bool = True) -> list[Case]:
    """Every altered form of one body."""
    def case(name, sent_body, where="", sent=REMOVED, place=()):
        raw = sent_body if isinstance(sent_body, bytes) else json.dumps(sent_body).encode()
        return Case(name, method, path, route, where, raw, sent, place)

    out = []
    for where in field_paths(body, deep=deep):
        value, name = at(body, where), path_name(body, where)
        entry = at(body, where[:-1])
        for label, new in value_alterations(value, str(where[-1]), entry.get("selectOptions") if where[-1] == "value" else ()):
            # The unknown text again, and it breaks the original's list each time.
            if where[-1] == "implementation" and label == "spaces around":
                continue
            out.append(case(label, altered(body, where, new), name, new, where))
        key = where[-1]
        new = other_value(value)
        out.append(case("name in other case", altered(body, where, new, key[0].upper() + key[1:]), name, new))
    whole = json.dumps(body).encode()
    out += [case("trailing comma", whole[:-1] + b",}"), case("not JSON", b"{not json"), case("empty body", b""),
            case("a list for the object", b"[" + whole + b"]"), case("null for the object", b"null"),
            case("text for the object", b'"zz"')]
    # A settings page of defaults would lock its user out.
    if not (NOT_ALTERED & body.keys()):
        out.append(case("empty object", b"{}"))
    if method == "PUT":
        for name, new in [("removed", REMOVED), ("null", None), ("0", 0), ("another id than the path's", 999999), ("text for a number", "zz"),
                          ("number as text", str(body.get("id")))]:
            out.append(case(f"id: {name}", altered(body, ("id",), new), "id", new))
    return out


UNUSUAL_IDS = ("0", "-1", "999999", "zz", str(INT_MAX + 1))


def query_alterations(name: str, value: str) -> list[tuple[str, str, list[str]]]:
    """The ways a parameter is altered: `(case, name to send, values)`."""
    out = [("missing", name, []), ("empty", name, [""]), ("name in other case", name.upper(), [value])]
    if name.lower() == "sortkey":
        new = [("unknown", "nosuchkey")]
    elif name.lower() == "sortdirection":
        new = [("unknown", "sideways"), ("number", "5")]
    elif value.lower() in ("true", "false"):
        new = [("text", "zz"), ("number", "1"), ("upper case", value.upper())]
    elif re.fullmatch(r"-?\d+", value):
        new = [("0", "0"), ("-1", "-1"), ("text", "zz"), ("unknown", "999999"), ("largest", str(INT_MAX)), ("too large", str(INT_MAX + 1)), ("fraction", "1.5")]
    elif re.match(r"\d{4}-\d\d-\d\d", value):
        new = [("not a date", "zz"), ("no such day", "2026-13-45"), ("month first", "10/02/2026"), ("day alone", "2026-10-02"),
               ("month as a word", "2 Oct 2026")]
    else:
        new = [("unknown", "zz")]
    out += [(case, name, [v]) for case, v in new]
    again = str(int(value) + 1) if re.fullmatch(r"\d+", value) else value
    out.append(("repeated", name, [value, again]))
    return out


def route_of(path: str) -> str:
    return re.sub(r"/-?\d+(?=/|$)", "/{id}", path)


def indexer_of(path: str) -> str:
    """The indexer a search or a download is about: its number in the path or
    in the first `indexerIds`; the others wait for each other."""
    found = re.match(r"/(?:api/v\d/indexer/)?(\d+)/", path) or re.search(r"[?&]indexerIds=(\d+)", path)
    return found.group(1) if found else ""


def read_cases(urls: list[str]) -> list[Case]:
    """The altered reads of some usual ones: each route with each of its
    parameters altered once, whatever the number of URLs that carry it."""
    out: list[Case] = []
    done: set[tuple[str, str]] = set()
    # The shortest URL that carries a parameter is the one altered.
    for url in sorted(set(urls), key=lambda u: (len(u), u)):
        path, _, query = url.partition("?")
        route = route_of(path)
        given = urllib.parse.parse_qsl(query, keep_blank_values=True)
        names = [n for n, _ in given]
        if (route, "") not in done:
            done.add((route, ""))
            out.append(Case("unaltered", "GET", url, route))
            for found in re.finditer(r"/(\d+)(?=/|$)", path):
                for new in UNUSUAL_IDS:
                    sent = path[:found.start(1)] + new + path[found.end(1):]
                    out.append(Case(f"id {new}", "GET", sent + (f"?{query}" if query else ""), route, "id"))
        more = [(n, v) for n, v in PAGING.items() if n not in names] if {"page", "pageSize"} & set(names) else []
        for name, value in given + more:
            if (route, name.lower()) in done or name.lower() == "apikey":
                continue
            done.add((route, name.lower()))
            for case, new_name, values in query_alterations(name, value):
                if case == "missing" and name not in names:
                    continue
                sent = []
                for n, v in given:
                    if n != name:
                        sent.append((n, v))
                sent += [(new_name, v) for v in values]
                q = urllib.parse.urlencode(sent)
                out.append(Case(case, "GET", path + (f"?{q}" if q else ""), route, name))
    return out


# ------------------------------------------------------------------ answers

@dataclass
class Answer:
    status: int  # 0: no answer
    headers: dict[str, str] = field(default_factory=dict)
    body: object = None

    @property
    def media(self) -> str:
        return self.headers.get("content-type", "").split(";")[0]


LAST_WRITE = re.compile(r"\?lastWrite=\d+")
MOMENT = re.compile(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?Z?")


# A download's address, encrypted anew in each answer of Prowlarr, and the date
# of a release, which the mock counts back from the moment it is asked.
SEALED = re.compile(rb"([?&;]link=|<pubDate>)[^&\"<]+")


# The originals say one or the other of the same qBittorrent that refuses them,
# by the version of its API they remember.
EITHER = re.compile(r"Unable to connect to qBittorrent|Authentication failure", re.I)


def steady(value, since: str):
    """The value without what changes from one answer to the next: the
    volatile names, a moment after `since` (the run's start), a stack trace."""
    if isinstance(value, dict):
        if EITHER.fullmatch(str(value.get("errorMessage"))):
            return {"errorMessage": "Unable to connect to qBittorrent, or authentication failure"}
        # An error's description is its exception and stack: its message stays.
        failure = value.keys() == {"message", "description"}
        return {k: steady(v, since) for k, v in value.items() if k not in VOLATILE and not (failure and k == "description")}
    if isinstance(value, list):
        return [steady(v, since) for v in value]
    if isinstance(value, str) and "lastWrite=" in value:
        return LAST_WRITE.sub("", value)
    if isinstance(value, str) and ("T" in value or " " in value):
        # Not later than now either, or a date of 2030 would be lost.
        now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S")
        return MOMENT.sub(lambda m: "<now>" if since <= m.group(0)[:19].replace(" ", "T") <= now else m.group(0), value)
    return value


def flat(value, path: str = "", out: dict | None = None) -> dict[str, object]:
    """Each leaf by its path; a list of named things by their names."""
    out = {} if out is None else out
    if isinstance(value, dict) and value:
        for k, v in value.items():
            flat(v, f"{path}.{k}" if path else k, out)
    elif isinstance(value, list) and value:
        names = [v.get("name") if isinstance(v, dict) else None for v in value]
        named = all(isinstance(n, str) for n in names) and len(set(names)) == len(names)
        for i, v in enumerate(value):
            flat(v, f"{path}[{names[i] if named else i}]", out)
    else:
        out[path] = value
    return out


MISSING = "<missing>"


def delta(before, after) -> dict[str, object]:
    """What changed, by path, with the new value."""
    a, b = flat(before), flat(after)
    return {k: b.get(k, MISSING) for k in {**a, **b} if k not in a or k not in b or not same(a[k], b[k])}


def same(a, b) -> bool:
    """Python takes 1 for true and 1.0 for 1; JSON's readers do not all."""
    return type(a) is type(b) and a == b


def general(text: str) -> str:
    """A message without what names the one case it is about."""
    text = text.split(" Path: ")[0].split(" | LineNumber")[0].strip().split("\n")[0]
    text = re.sub(r"'[^']*'|\"[^\"]*\"|‘[^’]*’", "'…'", text)
    text = re.sub(r"\$[.\[][^\s:]*", "$…", text)
    return re.sub(r"\d+", "N", text)[:140]


def message(body) -> str:
    """What an error says, without the case's own names and values."""
    if isinstance(body, dict) and isinstance(body.get("errors"), dict):
        texts = [m for v in body["errors"].values() for m in (v if isinstance(v, list) else [v])]
        return " + ".join(sorted({general(str(t)) for t in texts}))
    if isinstance(body, dict):
        return general(str(body.get("message") or body.get("title") or body.get("content") or json.dumps(body)))
    if isinstance(body, list) and body and all(isinstance(e, dict) and "errorMessage" in e for e in body):
        return " + ".join(sorted({general(str(e["errorMessage"])) for e in body}))
    return general(body if isinstance(body, str) else json.dumps(body))


def said(a: Answer) -> str:
    if a.status == 0:
        return f"no answer ({a.body})"
    if a.status < 400:
        return str(a.status)
    media = "" if a.media == "application/json" else f" {a.media or 'no type'}"
    return f"{a.status}{media}" + (f" “{message(a.body)}”" if a.body not in (None, "") else "")


def without_index(path: str) -> str:
    return re.sub(r"\[[^\]]*\]", "[]", path)


def effect(changes: dict[str, object], where: str, sent) -> str:
    """What a save left behind, in words that do not depend on the field."""
    if not changes:
        return "nothing changes"
    if "<read>" in changes:
        return f"it can no longer be read ({changes['<read>']})"
    plain = re.sub(r"^(.*?fields)\.(.+)$", r"\1[\2].value", where)
    named = {k: v for k, v in changes.items() if k == plain or without_index(k).replace("[]", "").startswith(where)}
    others = sorted({without_index(k).split(".")[0].split("[")[0] for k in changes if k not in named})
    parts = []
    if named:
        values = list(named.values())
        empty = all(v in (None, "", 0, False, MISSING) or v in ([], {}) for v in values)
        shown = "missing" if values[0] == MISSING else json.dumps(values[0])
        if len(values) == 1 and sent is not REMOVED and same(values[0], sent):
            parts.append("stored as sent")
        elif empty and type(values[0]) in (bool, int, float) and len(values) == 1:
            parts.append("becomes 0 or false")
        elif len(values) == 1 and empty:
            parts.append(f"becomes {shown}")
        elif empty:
            parts.append("emptied")
        elif len(values) == 1 and sent is not REMOVED and str(values[0]).lower() == str(sent).lower():
            parts.append("stored as text" if isinstance(values[0], str) else "stored in its own type")
        else:
            parts.append("another value stored")
    if others:
        parts.append(f"{'also ' if named else ''}changes {', '.join(others[:4])}{', …' if len(others) > 4 else ''}")
    return ", ".join(parts)


# --------------------------------------------------------------- comparison

# What was altered, whatever the type and the place: with what each side did
# of it, the cause of a difference.
FAMILIES = [
    ("a name in another case", re.compile(r"name in other case")),
    ("a trailing comma", re.compile(r"trailing comma")),
    ("a number as text", re.compile(r"(id: )?number as text")),
    ("a number at or past a limit", re.compile(r"number 0|number -1|largest number|(at|past) the limit .*|number of no member")),
    ("another valid value", re.compile(r"another valid name|valid name in other case")),
    ("spaces", re.compile(r"only spaces|spaces around")),
    ("ids in a list", re.compile(r"unknown id in a list|the same id twice")),
    ("another id in the body", re.compile(r"id: .*")),
    ("an unusual id in the path", re.compile(r"id \S+")),
    ("a body that is not the object", re.compile(r"not JSON|empty body|.* for the object")),
    ("a value of another type", re.compile(r".* for an? .*|boolean as text|fraction|number too large")),
    ("a missing or null value", re.compile(r"removed|missing|null")),
    ("an empty value", re.compile(r"empty.*")),
    ("nothing altered", re.compile(r"unaltered")),
]
LOSSES = re.compile(r"becomes|emptied|another value stored|no longer be read")
RANKS = ["Data is lost or corrupted", "What is stored differs", "The status differs", "The answer differs"]


def family_of(case: Case) -> str:
    if case.method == "GET" and case.name not in ("name in other case", "missing", "empty", "unaltered") and not case.name.startswith("id "):
        return "an unusual value of a parameter"
    return next((name for name, pattern in FAMILIES if pattern.fullmatch(case.name)), "an unknown text")


@dataclass
class Difference:
    case: Case
    original: str
    unarr: str
    rank: int  # an index of RANKS
    # What it is grouped by: the alteration's family and what each side did.
    cause: tuple[str, str, str] = ("", "", "")
    known: str = ""

    @property
    def request(self) -> str:
        return f"{self.case.method} {self.case.route}"

    @property
    def outcome(self) -> tuple[str, str]:
        """Both sides' words without what does not tell causes apart: the type
        a refusal names, whether it was a PUT or a POST."""
        def plain(text: str) -> str:
            text = text.replace(" application/problem+json", "")
            text = re.sub(r"converted to [^”]+", "converted", text)
            text = re.sub(r"is (invalid|not valid( for \w+)?)\.", "is not valid.", text)
            text = re.sub(r"; nothing (changes|created)$", "", text)
            return re.sub(r"^20[12](; nothing changes|; created)?(, |; |$)", r"saved\2", text).replace("saved; ", "saved, ") if self.case.method != "GET" else text
        return plain(self.original), plain(self.unarr)


def cause_of(case: Case, original: Answer, unarr: Answer) -> tuple[str, str, str]:
    """Two refusals differ in what is said, whatever was altered."""
    a, b = ("no answer" if x.status == 0 else "refused" if x.status >= 400 else "accepted" for x in (original, unarr))
    if a == b == "refused":
        return "any alteration", a, f"{b} with another {'text' if original.status == unarr.status else 'status'}"
    return family_of(case), a, b


def compared_headers(a: Answer, b: Answer) -> list[str]:
    return (["location"] if a.headers.get("location") != b.headers.get("location") else []) + (["content-type"] if a.media != b.media else [])


def difference(case: Case, original: Answer, unarr: Answer, stored: tuple[dict, dict] | None = None,
               own_content: bool = False, words=effect, usual: frozenset[str] = frozenset()) -> Difference | None:
    """The two answers to one case, and what each left behind. When that
    differs the answers' bodies do too, and need no words of their own.
    `usual` is what already differs when nothing is altered."""
    apart = stored is not None and stored[0] != stored[1]
    a, b = said(original), said(unarr)
    rank = len(RANKS)
    if original.status != unarr.status:
        rank = 2
    else:
        odd = [name for name in compared_headers(original, unarr) if name not in usual]
        if odd:
            rank = 3
            for name in odd:
                if name != "content-type" or original.status < 400:
                    values = [x.headers.get(name, "absent") for x in (original, unarr)]
                    plain = [re.sub(r"/\d+$", "/{id}", v) for v in values]
                    values = plain if plain[0] != plain[1] else values
                    a += f", {name} {values[0]}"
                    b += f", {name} {values[1]}"
        changes = [k for k in delta(original.body, unarr.body) if without_index(k) not in usual] if original.status < 400 else []
        if original.body != unarr.body and not (original.status < 400 and (own_content or usual and not changes)):
            rank = 3
            if original.status < 400 and not apart:
                where = sorted({"the field" if case.field and without_index(k) == case.field else without_index(k) for k in changes})
                b += f", other body: {', '.join(where[:4]).strip() or ('order' if isinstance(original.body, (dict, list)) else 'its text')}{', …' if len(where) > 4 else ''}"
            elif original.status >= 400 and a == b:
                b += ", in other words"
    left: list[str] = []
    if stored is not None:
        left = [words(s, case.field, case.sent) for s in stored]
        a, b = f"{a}; {left[0]}", f"{b}; {left[1]}"
        if apart:
            family = family_of(case)
            corrupt = family in ("a value of another type", "a number at or past a limit") and re.search("stored as (sent|text)", left[1]) and not re.search("stored as (sent|text)", left[0])
            rank = 0 if corrupt or LOSSES.search(left[1]) and not LOSSES.search(left[0]) else 1
            if left[0] == left[1]:
                b += " (not the same)"
    return None if rank == len(RANKS) else Difference(case, a, b, rank, cause_of(case, original, unarr))


def usual_difference(original: Answer, unarr: Answer) -> frozenset[str]:
    """What differs between two answers to the usual body: headers and fields."""
    return frozenset(compared_headers(original, unarr)) | {without_index(k) for k in delta(original.body, unarr.body)}


def matches(entry: dict, app: str, d: Difference) -> bool:
    return entry["app"] in ("*", app) and all(
        fnmatch.fnmatchcase(value.replace("[", "("), entry.get(key, "*").replace("[", "("))
        for key, value in [("request", d.request), ("case", d.case.name), ("field", d.case.field), ("original", d.original), ("unarr", d.unarr)])


def known_entries(of: str) -> list[dict]:
    """The entries of the known list for the requests or for the data
    (scripts/compare-unusual-data.py), which name themselves with `of`."""
    return [e for e in json.loads(KNOWN.read_text(encoding="utf-8")) if e.get("of", "requests") == of]


def apply_known(entries: list[dict], app: str, differences: list[Difference]) -> list[dict]:
    """Marks what is known; returns the entries for this application that
    matched nothing."""
    used = set()
    for d in differences:
        for i, entry in enumerate(entries):
            if matches(entry, app, d):
                d.known = d.known or entry["reason"]
                used.add(i)
    return [e for i, e in enumerate(entries) if i not in used and e["app"] in ("*", app)]


def grouped(differences: list[Difference]) -> list[dict]:
    """One group per cause: the same kind of alteration and the same thing done
    of it on each side. The ones that lose data first, then by size."""
    groups: dict[tuple, list[Difference]] = {}
    for d in differences:
        groups.setdefault((d.rank, d.case.method == "GET", *d.cause, d.known), []).append(d)
    out = []
    for (rank, _, family, original, unarr, known), ds in groups.items():
        details: dict[tuple[str, str], dict] = {}
        for d in ds:
            entry = details.setdefault(d.outcome, {"cases": {}, "fields": set()})
            entry["cases"][d.case.name] = entry["cases"].get(d.case.name, 0) + 1
            entry["fields"].add(f"{short(d.case.route)} {d.case.field}".strip() if d.case.method in ("GET", "DELETE") else
                                f"{short(d.case.route).removesuffix('/{id}').removesuffix('/1')} {d.case.field}".strip())
        out.append({"rank": rank, "methods": sorted({d.case.method for d in ds}), "family": family,
                    "original": original, "unarr": unarr, "known": known,
                    "count": len(ds), "example": ds[0].case,
                    "details": [{"original": k[0], "unarr": k[1], "cases": v["cases"], "fields": sorted(v["fields"])}
                                for k, v in sorted(details.items(), key=lambda x: -sum(x[1]["cases"].values()))]})
    return sorted(out, key=lambda g: (g["rank"], -g["count"], g["family"], g["original"]))


def short(route: str) -> str:
    return re.sub(r"^/api/v\d/", "", route)


# ------------------------------------------------------------------ the run

def moved(text: bytes, port: int, to: int) -> bytes:
    """The text with a port, in its field or in an address, turned into another."""
    return re.sub(rb"((?:[Pp]ort|value)\"\s*:\s*|[\w.]:)%d\b" % port, rb"\g<1>%d" % to, text) if port != to else text


class Side:
    """One running server, asked over connections that are kept, one a thread."""

    def __init__(self, name: str, port: int, mock: int = MOCK):
        self.name, self.port, self.mock = name, port, mock
        self.base = f"http://127.0.0.1:{port}"
        self.local = threading.local()
        self.sent = 0

    def connection(self, fresh: bool = False) -> http.client.HTTPConnection:
        if fresh or getattr(self.local, "conn", None) is None:
            self.local.conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=90)
        return self.local.conn


class Pair:
    """The two servers, asked together."""

    def __init__(self, sides: tuple[Side, Side], since: str, audit):
        self.sides, self.since, self.audit = sides, since, audit

    def send(self, side: Side, method: str, path: str, body: bytes | None, fresh: bool = False) -> None:
        headers = {"X-Api-Key": self.audit.API_KEY}
        if body is not None:
            headers["Content-Type"] = "application/json"
            # Each server's settings name its own port.
            body = body.replace(b'"port": %d' % self.sides[0].port, b'"port": %d' % side.port) if "config/host" in path else body
            body = moved(body, MOCK, side.mock)
        side.sent += 1
        side.connection(fresh).request(method, path, body=body, headers=headers)

    def receive(self, side: Side) -> Answer:
        conn = side.connection()
        response = conn.getresponse()
        # Each names itself and, original against original, a mock of its own.
        raw = moved(response.read().replace(side.base.encode(), b"<base>"), side.mock, MOCK)
        headers = self.audit.comparable_headers(side.base, response)
        raw = SEALED.sub(rb"\1...", raw)
        try:
            body = json.loads(raw) if raw else None
        except ValueError:
            body = raw.decode(errors="replace")
        body = steady(body, self.since)
        if isinstance(body, dict) and body.get("port") == side.port:
            body["port"] = "<port>"
        return Answer(response.status, headers, body)

    def one(self, i: int, method: str, path: str, body: bytes | None = None) -> Answer:
        side = self.sides[i]
        for fresh in (False, True):
            try:
                self.send(side, method, path, body, fresh)
                return self.receive(side)
            except (http.client.HTTPException, OSError) as e:
                failure = e
                side.local.conn = None
                if isinstance(e, TimeoutError):
                    break
        return Answer(0, {}, type(failure).__name__)

    def ask(self, method: str, path: str, body: bytes | None = None) -> tuple[Answer, Answer]:
        """Both at once: the second is sent before the first has answered. Not
        for a root folder, where both would try the same file at once."""
        if "/rootfolder" in path and method != "GET":
            return self.one(0, method, path, body), self.one(1, method, path, body)
        try:
            for side in self.sides:
                self.send(side, method, path, body)
            return self.receive(self.sides[0]), self.receive(self.sides[1])
        except (http.client.HTTPException, OSError):
            for side in self.sides:
                side.local.conn = None
            if method == "GET":
                return self.one(0, method, path), self.one(1, method, path)
            # A write may have been done: the caller cannot tell, and says so.
            return Answer(0, {}, "connection lost"), Answer(0, {}, "connection lost")


class Lost(Exception):
    """A case could not be undone: fresh copies are needed."""


@dataclass
class Group:
    """The cases of one resource by one method, resumed where they stopped
    after a restart."""

    resource: str
    kind: str  # page, item, create, delete
    path: str
    pick: int = 0  # which item of the collection
    seed: bytes | None = None
    first: bool = True  # of its resource and kind
    fresh: bool = False  # asked once for a fresh copy to start from
    again: int = -1  # the case asked for again from a fresh copy
    limits: list = field(default_factory=list)  # found on the way: the case, and those at the limits it names
    next: int = 0
    total: int | None = None

    @property
    def lane(self) -> str:
        return LANES.get(self.resource, self.resource)


# What an original says at times and not at others, several in a row included.
PASSING = re.compile(r"error occurred while sending|SSL connection|Unable to (connect|post)|implementationName")


def limit_cases(case: Case, body: dict, limits: list[tuple[str, int]]) -> list[Case]:
    return [Case(name, case.method, case.path, case.route, case.field, json.dumps(altered(body, case.at, new)).encode(), new, case.at)
            for name, new in limits]


class Runner:
    def __init__(self, app: str, pair: Pair, differences: list[Difference], problems: list[str]):
        self.app, self.pair, self.differences, self.problems = app, pair, differences, problems
        self.api = API[app]
        self.confirmed: set[tuple] = set()

    def add(self, *args, **kwargs) -> None:
        d = difference(*args, **kwargs)
        if d:
            self.differences.append(d)

    def twice(self, once) -> None:
        """Run a case, and again when it differs in a way its request has not
        yet: a connection that failed once is no difference. `once` returns
        the difference, and why the case cannot be undone when it cannot."""
        d, lost = once()
        tries = 1
        while d and not lost and (d.request, d.cause, d.outcome) not in self.confirmed:
            if tries >= (6 if PASSING.search(d.original + d.unarr) else 2):
                self.confirmed.add((d.request, d.cause, d.outcome))
                break
            d, lost = once()
            tries += 1
        if d:
            self.differences.append(d)
        if lost:
            raise Lost(lost)

    # Reads.
    def read(self, case: Case) -> None:
        self.twice(lambda: (difference(case, *self.pair.ask("GET", case.path), own_content=bool(OWN_CONTENT.search(case.route))), ""))

    # Saves.
    def every(self, group: Group, cases: list[Case], body: dict, once) -> None:
        """The cases from `group.next` on, then those at the limits the
        original names on the way; a restart finds them in the group."""
        for case, limits in group.limits:
            cases += limit_cases(case, body, limits)
        while group.next < len(cases):
            case = cases[group.next]
            group.next += 1
            group.total = len(cases)
            said_by: list[Answer] = []
            try:
                self.twice(lambda: once(case, said_by))
            finally:
                new = []
                if case.at and type(case.sent) is int and said_by:
                    tried = [at(body, case.at), *(c.sent for c in cases if c.at == case.at and type(c.sent) is int)]
                    new = [(n, v) for n, v in limits_of(said_by[0].body) if v not in tried]
                if new:
                    group.limits.append((case, new))
                    cases += limit_cases(case, body, new)
                    group.total = len(cases)

    def settle(self) -> None:
        """Wait until neither server has a command left to run."""
        for i in (0, 1):
            for _ in range(600):
                answer = self.pair.one(i, "GET", f"{self.api}/command")
                if not any(c.get("status") in ("queued", "started") for c in answer.body or [] if isinstance(c, dict)):
                    break
                time.sleep(0.05)
            else:
                self.problems.append(f"{self.pair.sides[i].name}: its commands had not ended after 30 s")

    def item(self, i: int, path: str):
        answer = self.pair.one(i, "GET", path)
        return answer.body if answer.status == 200 else {"<read>": said(answer)}

    def items(self, path: str):
        return tuple(a.body if a.status == 200 else {"<read>": said(a)} for a in self.pair.ask("GET", path))

    def run(self, group: Group) -> None:
        """Every case of a group from `group.next` on; Lost when one cannot
        be undone."""
        {"page": self.saves, "item": self.saves, "create": self.creations, "delete": self.deletions}[group.kind](group)

    def saves(self, group: Group) -> None:
        path = group.path
        if group.kind == "item":
            if group.seed is not None:
                made = self.pair.ask("POST", group.path, group.seed)
                if any(a.status != 201 for a in made):
                    self.problems.append(f"PUT {group.resource}: none to save, and none could be created ({said(made[0])} / {said(made[1])})")
                    group.next = group.total = 0
                    return
                ids = {a.body["id"] for a in made}
                if len(ids) != 1:
                    raise Lost
                path = f"{group.path}/{ids.pop()}"
            else:
                path = f"{group.path}/{group.pick}"
        body = self.items(path)[0]
        if not isinstance(body, dict) or "<read>" in body:
            self.problems.append(f"PUT {short(path)}: cannot be read")
            group.total = group.next
            return
        if body.get("port") == "<port>":
            body["port"] = self.pair.sides[0].port
        body = quiet(body)
        if group.kind == "page":
            path = f"{path}/{body.get('id', 1)}"
        route = route_of(path) if group.kind == "item" else path
        usual = json.dumps(body).encode()
        # As it is, first: what later cases are compared with.
        a, b = self.pair.ask("PUT", path, usual)
        if group.next == 0:
            self.add(Case("unaltered", "PUT", path, route, "", usual), a, b, own_content=group.resource in LIBRARY)
        known = usual_difference(a, b)
        if a.status >= 400 or b.status >= 400:
            self.problems.append(f"PUT {short(path)}: refused as it is ({said(a)} / {said(b)})")
            group.total = group.next
            return
        before = self.items(path)
        cases = body_cases("PUT", path, route, body)

        def once(case: Case, said_by: list[Answer]) -> tuple[Difference | None, str]:
            a, b = self.pair.ask("PUT", path, case.body)
            said_by.append(a)
            if group.resource in LIBRARY:
                # A save can start a refresh (another series type does).
                self.settle()
            after = self.items(path)
            left = tuple(read_back(x, y) for x, y in zip(before, after))
            d = difference(case, a, b, stored=left, usual=known, own_content=group.resource in LIBRARY)
            for i in (0, 1):
                if left[i]:
                    self.pair.one(i, "PUT", path, usual)
                    still = read_back(before[i], self.item(i, path))
                    if still:
                        return d, f"{self.pair.sides[i].name}, {case.name} {case.field}: {str(still)[:200]}"
            return d, ""

        self.every(group, cases, body, once)
        if group.seed is not None:
            self.pair.ask("DELETE", path)

    def collection(self, group: Group) -> tuple[dict, dict]:
        """What there is, on each side: `{(resource, id): item}`."""
        out: tuple[dict, dict] = ({}, {})
        for resource in CREATES.get(group.resource, (group.resource,)):
            for i, listed in enumerate(self.items(f"{self.api}/{resource}")):
                if isinstance(listed, list):
                    out[i].update({(resource, x.get("id")): x for x in listed})
                else:
                    out[i][("<read>", 0)] = listed["<read>"] if isinstance(listed, dict) and "<read>" in listed else listed
        return out

    def creations(self, group: Group) -> None:
        body = json.loads(group.seed)
        path = group.path
        before = self.collection(group)
        if any(("<read>", 0) in b for b in before) and not group.fresh:
            group.fresh = True
            raise Lost("a list cannot be read after an earlier case")

        deleted: list[tuple[int, Answer] | None] = [None, None]

        def create(case: Case) -> tuple[tuple[Answer, Answer], tuple]:
            answers = self.pair.ask("POST", path, case.body)
            if group.resource in LIBRARY:
                self.settle()
            after = self.collection(group)
            made = []
            for i in (0, 1):
                new = [k for k in after[i] if k not in before[i]]
                # The one asked for first, then what came with it.
                new.sort(key=lambda k: k[0] != group.resource)
                made.append([nameless(after[i][k]) for k in new])
                for k in new:
                    if isinstance(answers[i].body, dict) and answers[i].body.get("id") == k[1]:
                        answers[i].body = nameless(answers[i].body)
                        answers[i].headers["location"] = re.sub(rf"/{k[1]}$", "/{id}", answers[i].headers.get("location", "absent"))
                for k in new:
                    answer = self.pair.one(i, "DELETE", f"{self.api}/{k[0]}/{k[1]}")
                    if k[0] == group.resource:
                        deleted[i] = k[1], answer
            if any(made):
                if group.resource in LIBRARY:
                    self.settle()
                after = self.collection(group)
            lost = [f"{self.pair.sides[i].name} {sorted(map(str, after[i].keys() ^ before[i].keys()))[:3]}" for i in (0, 1)
                    if after[i].keys() != before[i].keys()]
            return answers, (made, lost)

        usual = Case("unaltered", "POST", path, path, "", json.dumps(body).encode())
        (a, b), (reference, lost) = create(usual)
        if group.next == 0:
            self.add(usual, a, b, own_content=group.resource in LIBRARY)
            if all(deleted):
                (new, x), (_, y) = deleted
                self.add(Case("unaltered", "DELETE", f"{path}/{new}", f"{path}/{{id}}"), x, y)
        known = usual_difference(a, b)
        if lost:
            self.problems.append(f"POST {group.resource}: what it creates cannot be deleted")
        elif not all(reference):
            self.problems.append(f"POST {group.resource}: not created as it is ({said(a)} / {said(b)})")
        if lost or not all(reference):
            group.total = group.next
            return
        cases = body_cases("POST", path, path, body, deep=group.resource not in LIBRARY)
        # An unknown implementation is created, and the original's list fails
        # from then on: once is enough, and last.
        breaking = [c for c in cases if c.field == "implementation" and c.name == "unknown text"]
        cases = [c for c in cases if c not in breaking] + (breaking if group.first else [])

        def once(case: Case, said_by: list[Answer]) -> tuple[Difference | None, str]:
            (a, b), (made, lost) = create(case)
            if case.field.lower() != "name" and group.again != group.next and any("Should be unique" in said(x) for x in (a, b)):
                # An earlier case left one that no list shows.
                group.again = group.next
                group.next -= 1
                raise Lost("its name is taken")
            said_by.append(a)
            # Against the one created by the usual body; none is a change too.
            left = tuple({"<created>": len(m)} if len(m) != len(r) else delta(r[0], m[0]) for r, m in zip(reference, made))
            d = difference(case, a, b, stored=left, words=creation, usual=known, own_content=group.resource in LIBRARY)
            return d, f"{case.name} {case.field}: {', '.join(lost)}" if lost else ""

        self.every(group, cases, body, once)

    def deletions(self, group: Group) -> None:
        before = self.collection(group)
        group.total = len(UNUSUAL_IDS)
        while group.next < len(UNUSUAL_IDS):
            new = UNUSUAL_IDS[group.next]
            group.next += 1
            path = f"{group.path}/{new}"
            a, b = self.pair.ask("DELETE", path)
            self.add(Case(f"id {new}", "DELETE", path, f"{group.path}/{{id}}", "id"), a, b)
            after = self.collection(group)
            if any(after[i].keys() != before[i].keys() for i in (0, 1)):
                self.problems.append(f"DELETE {short(path)} deleted something")
                raise Lost


def read_back(before, after) -> dict[str, object]:
    if isinstance(after, dict) and "<read>" in after:
        return after
    return delta(before, after)


def creation(changes: dict[str, object], where: str, sent) -> str:
    """`effect` for a POST, whose changes are against what the usual body creates."""
    if "<created>" in changes:
        return "nothing created" if changes["<created>"] == 0 else f"{changes['<created>']} created"
    return f"created, {effect(changes, where, sent)}" if changes else "created"


GIVEN_IDS = {"id", "albumId", "artistId", "artistMetadataId", "movieMetadataId"}


def unnumbered(value):
    """The value without the ids each server gives on its own to what it takes
    from a metadata server (an album has a `foreignAlbumId` beside its id), and
    without `addOptions`, kept only until the refresh of what is added starts."""
    if isinstance(value, list):
        return [unnumbered(v) for v in value]
    if not isinstance(value, dict):
        return value
    given = "movieMetadataId" in value or any(k.startswith("foreign") for k in value)
    return {k: unnumbered(v) for k, v in value.items() if k != "addOptions" and not (given and k in GIVEN_IDS)}


def nameless(item):
    """A new item without its id, in its covers' addresses too, and without
    those of what came with it."""
    if not isinstance(item, dict):
        return item
    text = json.dumps(unnumbered({k: v for k, v in item.items() if k != "id"}))
    return json.loads(re.sub(r"(/MediaCover/(?:Albums/|Artists/)?)\d+/", r"\1{id}/", text))


def quiet(body: dict) -> dict:
    """A provider switched off, so that saving it asks its server nothing."""
    if body.get("allowedHosts") == "*":
        # What Radarr answers for "any" and refuses to save.
        return {**body, "allowedHosts": ""}
    if "implementation" not in body:
        return body
    body = json.loads(json.dumps(body).replace(f'"{MASK}"', f'"{SECRET}"'))
    off = {k: False for k, v in body.items() if isinstance(v, bool) and (k in SWITCHES or re.match(r"on[A-Z]", k))}
    if "syncLevel" in body:
        off["syncLevel"] = "disabled"
    return {**body, **off}


def bodies_of(app: str, audit_goldens) -> dict[str, bytes]:
    """The recorded bodies of the application, by file name; the main set's
    win. A `$from` body is resolved against the answers recorded beside it."""
    out: dict[str, bytes] = {}
    for folder in sorted((REPO / "tests/fixtures" / app).glob("golden*/bodies")):
        for file in folder.glob("*.json"):
            if file.stem not in out:
                try:
                    out[file.stem] = audit_goldens.derive_body(file.read_bytes(), folder.parent)
                except (OSError, KeyError, ValueError, IndexError):
                    continue
    return out


def plan(app: str, runner: Runner, routes: dict, bodies: dict[str, bytes], reads: list[str]) -> list[Group]:
    """The groups of the application, from the routes Unarr serves and what
    the fixture holds; `reads` are URLs that list what needs a parameter to
    be listed (the files of a series)."""
    api = API[app]
    groups: list[Group] = []
    verbs: dict[str, set[str]] = {}
    for verb, route in routes:
        verbs.setdefault(route.removeprefix("api/v3/").removeprefix("api/v1/"), set()).add(verb)
    for route in sorted(verbs):
        resource, _, rest = route.partition("/{id}")
        if route == resource or rest:
            continue
        if resource in NOT_SAVED:
            runner.problems.append(f"{resource}: left out (NOT_SAVED in the script)")
            continue
        path = f"{api}/{resource}"
        if resource.startswith("config/"):
            groups.append(Group(resource, "page", path))
            continue
        items: list[dict] = []
        for url in [path, *(u for u in reads if u.startswith(f"{path}?"))][:6]:
            listed = runner.items(url)[0]
            items = [x for x in listed if isinstance(x, dict) and x.get("id")] if isinstance(listed, list) else []
            if items:
                break
        seed = bodies.get(SEEDS.get(resource, f"{resource}-create"))
        # Lidarr's profile None cannot be saved.
        items = [x for x in items if x.get("name") != "None"] or items
        # One of each implementation; of the rest the last one, since the
        # first may be the default that cannot change (a delay profile).
        chosen = list({(x.get("implementation"), x.get("definitionName") if x.get("implementation") != "Cardigann" else None): x
                       for x in reversed(items)}.values()) if items and "implementation" in items[0] else items[-1:]
        creates = "POST" in verbs.get(resource, ())
        if "PUT" in verbs[route]:
            groups += [Group(resource, "item", path, x["id"]) for x in chosen]
            if not chosen and creates and seed:
                groups.append(Group(resource, "item", path, seed=seed))
        if creates:
            # A recorded quality profile names the custom formats of its own run.
            copied = chosen and ("implementation" in chosen[0] or resource == "qualityprofile")
            seeds = [seed] if seed and not copied else [copy_of(x) for x in chosen]
            groups += [Group(resource, "create", path, seed=s) for s in seeds]
        if "PUT" in verbs[route] | verbs.get(resource, set()) and not (groups and groups[-1].resource == resource):
            runner.problems.append(f"{resource}: nothing to save in the fixture or the recorded bodies")
        if "DELETE" in verbs[route]:
            groups.append(Group(resource, "delete", path))
    seen = set()
    for g in groups:
        g.first = (g.resource, g.kind) not in seen
        seen.add((g.resource, g.kind))
    return groups


def copy_of(item: dict) -> bytes:
    """A body that creates another one like it."""
    body = {k: v for k, v in quiet(item).items() if k != "id"}
    # A tag's label takes no space.
    for name, end in (("name", " again"), ("label", "-again")):
        if name in body:
            body[name] += end
    return json.dumps(body).encode()


def resolved(requests: str, golden: Path) -> list[str]:
    """The GET lines that name an id by the answer it comes from
    (`{id:artist}`), with the id of the recorded one."""
    def recorded(found: re.Match) -> str:
        body = json.loads((golden / f"{found.group(1)}.json").read_text(encoding="utf-8"))["body"]
        return str((body[0] if isinstance(body, list) else body)["id"])

    out = []
    for line in requests.splitlines():
        words = line.split()
        if len(words) > 2 and words[1] == "GET" and "{id:" in words[2] and "/command/" not in words[2]:
            try:
                out.append(re.sub(r"\{id:([^}]+)\}", recorded, words[2]))
            except (OSError, KeyError, IndexError, TypeError, ValueError):
                continue  # What the recording itself had made.
    return out


def usual_reads(app: str, routes: dict, audit) -> list[str]:
    """The URLs to alter: the golden list's, and the routes of Unarr's
    router it does not ask for."""
    golden = REPO / f"tests/fixtures/{app}/golden"
    urls = [path for _, _, path, _, _ in audit.golden_gets(golden / "requests.txt")]
    urls += resolved((golden / "requests.txt").read_text(encoding="utf-8"), golden)
    asked = {route_of(u.partition("?")[0]).lower() for u in urls}
    for verb, route in routes:
        # Prowlarr's `/{id}/api` is no route of the API: the golden list has it.
        if verb != "GET" or route.startswith("{"):
            continue
        route = f"/{route}" if route.startswith("api/") else f"{API[app]}/{route}"
        if route not in asked and "{" not in route.replace("/{id}", ""):
            urls.append(route.replace("{id}", "1"))
    return [u for u in urls if not NOT_READ.search(u.partition("?")[0])]


class Servers:
    """Starts both sides on fresh copies, and stops them."""

    def __init__(self, app: str, against: str, unarrd: Path, out: Path):
        self.app, self.against, self.unarrd, self.out = app, against, unarrd, out
        self.checks = load_script("upstream-checks")
        self.tasks = load_script("compare-prowlarr").mark_tasks_run
        self.running: list = []
        self.starts = 0

    def confinement(self, port: int) -> Path:
        """What GOLDEN_SETUP runs on the original's copy: the mock as the
        proxy of its settings too, so that both start from the same database."""
        script = self.out / f"confine-{port}.sh"
        script.write_text(f"exec {shlex.join([sys.executable, '-I', str(SCRIPTS / 'confine-to-mock.py')])} "
                          f"\"$1/$2\" --app {self.app} --port {port}\n")
        return script

    def original(self, port: int, second: bool = False):
        mock = SECOND_MOCK if second else MOCK
        cache = None
        if second:
            # The same binary, another working folder.
            cache = self.out / "second"
            cache.mkdir(parents=True, exist_ok=True)
            first = Path(os.environ.get("UNARR_CACHE") or REPO / ".cache" / self.app)
            for name in (self.app.capitalize(), "Indexers"):
                if (first / name).exists() and not (cache / name).exists():
                    (cache / name).symlink_to(first / name)
        return self.checks.start_original(self.app, port, self.out / f"original-{port}.log", cache=cache,
                                          extra={"MOCK_PORT": str(mock), "GOLDEN_SETUP": str(self.confinement(mock))})

    def prepare(self, app: str, db: Path) -> None:
        self.tasks(db)
        setup = REPO / f"tests/fixtures/{app}/golden/setup.sql"
        if setup.is_file():
            c = sqlite3.connect(db)
            c.executescript(setup.read_text(encoding="utf-8"))
            c.commit()
            c.close()

    def start(self) -> tuple[Side, Side]:
        self.stop()
        self.starts += 1
        port = self.checks.original_port(self.app, audit=True)
        self.running.append(self.original(port))
        ours = self.checks.UNARR_PORTS[self.app]
        if self.against == "original":
            self.running.append(self.original(ours, second=True))
        else:
            self.running.append(self.checks.start_unarrd(self.unarrd, self.out / "unarr", self.out / "unarrd.log", (self.app,), self.prepare))
        return Side("original", port), Side("unarr", ours, SECOND_MOCK if self.against == "original" else MOCK)

    def stop(self) -> None:
        for process in reversed(self.running):
            process.stop()
        self.running = []


def compare(app: str, args, out: Path) -> dict:
    began = time.monotonic()
    audit = load_script("http-audit")
    routes = load_script("route-audit").unarr_routes(app)
    bodies = bodies_of(app, load_script("record-golden"))
    since = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(minutes=1)).strftime("%Y-%m-%dT%H:%M:%S")
    differences: list[Difference] = []
    problems: list[str] = []
    servers = Servers(app, args.against, args.unarrd, out)
    requests = 0

    def ended(*_) -> None:
        """Stopped from outside: the servers go too."""
        servers.stop()
        os._exit(143)

    signal.signal(signal.SIGTERM, ended)

    def fresh() -> Runner:
        sides = servers.start()
        # The fixture script empties its folders at each start.
        for folder in ("/downloads/completed", "/downloads/complete", "/downloads/library"):
            Path(folder).mkdir(parents=True, exist_ok=True)
        return Runner(app, Pair(sides, since, audit), differences, problems)

    def wanted(resource: str) -> bool:
        return not args.only or any(fnmatch.fnmatchcase(resource, p) for p in args.only)

    def lane(runner: Runner, groups: list[Group]) -> list[Group]:
        """The groups left when one lost its way."""
        for i, group in enumerate(groups):
            try:
                t = time.monotonic()
                runner.run(group)
                if time.monotonic() - t > 20:
                    log(f"{app}: {group.kind} {group.resource}: {group.total} cases, {time.monotonic() - t:.0f} s")
            except Lost as e:
                log(f"{app}: {group.kind} {group.resource}: case {group.next} of {group.total} cannot be undone ({e})")
                return groups[i:]
        return []

    try:
        runner = fresh()
        urls = usual_reads(app, routes, audit)
        reads = [c for c in read_cases(urls) if wanted(short(c.route))]
        with ThreadPoolExecutor(THREADS) as pool:
            list(pool.map(runner.read, [c for c in reads if not ACTING.search(c.route)]))
        log(f"{app}: reads done, {time.monotonic() - began:.0f} s")
        lanes: dict[str, list[Group]] = {}
        for group in plan(app, runner, routes, bodies, urls):
            if wanted(group.resource):
                lanes.setdefault(group.lane, []).append(group)
        every = [g for gs in lanes.values() for g in gs]
        for number in range(len(FIRST) + 1):
            now = {k: gs for k, gs in lanes.items() if phase(k) == number}
            while now:
                with ThreadPoolExecutor(THREADS) as pool:
                    left = list(pool.map(lambda gs: lane(runner, gs), sorted(now.values(), key=len, reverse=True)))
                now = {gs[0].lane: gs for gs in left if gs}
                if now:
                    requests += runner.pair.sides[0].sent
                    log(f"{app}: starting again for {', '.join(now)}, {time.monotonic() - began:.0f} s")
                    runner = fresh()
        acting: dict[str, list[Case]] = {}
        for case in reads:
            if ACTING.search(case.route):
                acting.setdefault(indexer_of(case.path), []).append(case)
        with ThreadPoolExecutor(THREADS) as pool:
            list(pool.map(lambda cases: [runner.read(c) for c in cases], acting.values()))
        requests += runner.pair.sides[0].sent
    finally:
        servers.stop()

    known = known_entries("requests")
    unused = apply_known(known, app, differences)
    return {"app": app, "seconds": round(time.monotonic() - began), "requests": requests, "starts": servers.starts,
            "cases": len(reads) + sum(g.total or 0 for g in every), "problems": sorted(set(problems)), "groups": grouped(differences),
            "each": [{"request": d.request, "case": d.case.name, "field": d.case.field, "original": d.original, "unarr": d.unarr,
                      "rank": d.rank, "known": d.known}
                     for d in differences],
            "differences": sum(not d.known for d in differences), "known": sum(bool(d.known) for d in differences),
            "unused": [] if args.only else unused}


# --------------------------------------------------------------- the report

def curl(case: Case, port: str, file: str | None) -> str:
    key = "0123456789abcdef0123456789abcdef"
    words = ["curl", "-g", "-X", case.method, "-H", f"X-Api-Key: {key}"]
    if case.body is not None:
        words += ["-H", "Content-Type: application/json", "--data-binary", f"@{file}" if file else case.body.decode()]
    return shlex.join([*words, f"http://127.0.0.1:{port}{case.path}"])


# How much of a group the report shows; report.json has it all.
OUTCOMES, FIELDS = 8, 6


def markdown(result: dict, out: Path, against: str, title: str = "Unusual requests", ranks: list[str] = RANKS) -> str:
    """The report; the bodies too long for a line go to files beside it."""
    lines = [f"# {title}, {result['app'].capitalize()}: original and {against.capitalize()}", "",
             f"{result['cases']} cases, {result['requests']} requests to each side, {result['seconds']} s, "
             f"{result['starts']} starts. {result['differences']} cases differ, {result['known']} more by decision.", ""]
    number = 0
    wanted = [g for g in result["groups"] if not g["known"]]
    for rank, heading in enumerate(ranks):
        groups = [g for g in wanted if g["rank"] == rank]
        if not groups:
            continue
        lines += [f"## {heading}", ""]
        for g in groups:
            number += 1
            case, file = g["example"], None
            if case.body is not None and len(case.body) > 200:
                file = out / "requests" / f"{number}.json"
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_bytes(case.body)
            lines += [f"### {number}. {g['family'].capitalize()}: {g['original']} by the original, {g['unarr']} by {against.capitalize()}", "",
                      f"{', '.join(g['methods'])}, {g['count']} case{'s' if g['count'] > 1 else ''}.", ""]
            for d in g["details"][:OUTCOMES]:
                fields = d["fields"]
                names = ", ".join(f"{n} ({c})" if c > 1 else n for n, c in d["cases"].items())
                lines.append(f"- {d['original']} → {d['unarr']}: {names}: {', '.join(fields[:FIELDS])}"
                             f"{f' and {len(fields) - FIELDS} more' if len(fields) > FIELDS else ''}")
            if len(g["details"]) > OUTCOMES:
                rest = g["details"][OUTCOMES:]
                lines.append(f"- {len(rest)} other outcomes, {sum(sum(d['cases'].values()) for d in rest)} cases: in report.json")
            if not case.path:  # what is on the disk: no request shows it
                lines.append("")
                continue
            lines += ["", f"To repeat one ({f'{case.field}, ' if case.field else ''}{case.name}):", "",
                      f"    {curl(case, 'PORT', os.path.relpath(file, REPO) if file else None)}", ""]
    kept: dict[str, int] = {}
    for g in result["groups"]:
        if g["known"]:
            kept[g["known"]] = kept.get(g["known"], 0) + g["count"]
    for title, rows in [("Differences by decision", [f"- {n}: {reason}" for reason, n in kept.items()]),
                        ("Entries of the known list that matched nothing", [f"- {json.dumps(e, ensure_ascii=False)}" for e in result["unused"]]),
                        ("Not compared", [f"- {p}" for p in result["problems"]])]:
        if rows:
            lines += [f"## {title}", "", *rows, ""]
    return "\n".join(lines)


def require_built(parser, args, apps, originals) -> None:
    """Stops when a side is not there to be started."""
    for app in apps:
        if not originals.original_binary(app).is_file():
            parser.error(f"no {originals.original_binary(app)}: run 'make ui' first")
    if args.against == "unarr" and not args.unarrd.is_file():
        parser.error(f"no {args.unarrd}: run 'make build' first")


def report_all(apps, args, compared, **words) -> int:
    """Compares each application and writes its report; 1 when one differs."""
    worst = 0
    for app in apps:
        out = args.out / app
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir(parents=True)
        result = compared(app, args, out)
        (out / "report.md").write_text(markdown(result, out, args.against, **words), encoding="utf-8")
        groups = [{**g, "example": {**vars(g["example"]), "sent": None, "body": (g["example"].body or b"").decode()}} for g in result["groups"]]
        (out / "report.json").write_text(json.dumps({**result, "groups": groups}, indent=1, ensure_ascii=False), encoding="utf-8")
        print(f"{app}: {result['cases']} cases, {result['requests']} requests, {result['seconds']} s: {result['differences']} differ in "
              f"{sum(not g['known'] for g in result['groups'])} groups, {result['known']} more by decision, "
              f"{len(result['unused'])} known entries unused; {os.path.relpath(out / 'report.md')}", flush=True)
        worst = max(worst, int(result["differences"] > 0))
    return worst


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--app", choices=APPS, action="append", help="one application (default: the four)")
    parser.add_argument("--against", choices=["unarr", "original"], default="unarr",
                        help="original: the original against itself, which must report nothing")
    parser.add_argument("--unarrd", type=Path, default=REPO / "target/debug/unarrd")
    parser.add_argument("--out", type=Path, default=REPO / ".cache/compare-unusual")
    parser.add_argument("--only", action="append", help="only the resources that match, such as 'config/*'")
    parser.add_argument("--network", action="store_true", help="where user namespaces are off: the mock alone keeps the servers in")
    args = parser.parse_args()
    args.unarrd, args.out = args.unarrd.resolve(), args.out.resolve()
    originals = load_script("compare-originals")
    apps = args.app or APPS
    require_built(parser, args, apps, originals)
    if not args.network:
        originals.isolate()
    return report_all(apps, args, compare)


if __name__ == "__main__":
    sys.exit(main())
