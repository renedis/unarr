#!/usr/bin/env python3
"""Compare what two servers answer outside the JSON body: status and headers.

The golden replay compares bodies. This sends the same requests to the
original (``--original``) and to Unarr (``--unarr``), both running on the
same fixture, and reports where the status line or the headers a client can
depend on differ. It only reads: the GET lines of a golden request list,
plus probes of the edges (no key, a wrong key, an unknown route, a method
the route does not take, a body that is not JSON, a preflight, an
``Accept`` without JSON). ``--app``
says whose routes the probes ask for (``radarr``, the default,
``sonarr``, ``prowlarr`` or ``lidarr``; Prowlarr's and Lidarr's probes add
the GET paths their UI reads).

    scripts/radarr-fixture.sh shell &                 # the original on 7878
    unarrd --personalities radarr ...                  # Unarr on another port
    scripts/http-audit.py --original http://127.0.0.1:7878 \
        --unarr http://127.0.0.1:7879 \
        --requests tests/fixtures/radarr/golden/requests.txt

Exit status 1 when something differs, so it can gate a release; what
``DELIBERATE`` lists is reported and does not count.
"""

import argparse
import http.client
import importlib.util
import json
import sys
import urllib.parse
from pathlib import Path

API_KEY = "0123456789abcdef0123456789abcdef"

# Headers whose presence and value a client, a proxy or a browser acts on.
COMPARED = [
    "content-type",
    "cache-control",
    "pragma",
    "expires",
    "vary",
    "location",
    "www-authenticate",
    "content-encoding",
    "content-disposition",
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "x-application-version",
    "x-content-type-options",
    "allow",
]

# Present or absent, whatever the value.
PRESENCE = ["set-cookie", "etag", "last-modified"]

# Differences Unarr keeps on purpose, `(path, header)`: reported, not counted.
# The originals let `/ping` be cached for a year, as they do any path that
# is neither the API nor a page; a proxy that did would answer the health
# check itself.
DELIBERATE = {("/ping", "cache-control"), ("/ping", "last-modified")}


# The GET paths Prowlarr's UI asks for (its `frontend/src` at the pin), each
# compared as a probe: a route the UI needs and Unarr lacks shows here.
PROWLARR_UI_GETS = [
    "applications", "applications/schema", "appprofile", "appprofile/schema", "command",
    "config/development", "config/host", "config/ui", "config/downloadclient", "customfilter",
    "diskspace", "downloadclient", "downloadclient/schema", "health", "history?page=1&pageSize=20",
    "history/indexer?indexerId=1", "indexer", "indexer/categories", "indexerproxy",
    "indexerproxy/schema", "indexerstats", "indexerstatus", "localization", "localization/options",
    "log?page=1&pageSize=50", "log/file", "log/file/update", "notification", "notification/schema",
    "system/backup", "system/status", "system/task", "tag", "tag/detail", "update",
    "filesystem?path=/&includeFiles=false", "filesystem/type?path=/", "system/routes",
]


# The GET paths Lidarr's UI asks for (its `frontend/src` at the pin) that
# the golden list does not already read, each compared as a probe.
LIDARR_UI_GETS = [
    "delayprofile/schema", "parse?title=Artist%20-%20Album%20(2001)%20FLAC", "metadataprofile/schema",
    "qualityprofile/schema", "releaseprofile", "customformat/schema", "autotagging/schema",
    "importlist/schema", "importlistexclusion", "metadata/schema", "notification/schema",
    "downloadclient/schema", "indexer/schema", "indexerflag", "language", "localization",
    "system/routes", "system/backup", "update", "log/file", "log/file/update",
    "wanted/missing?page=1&pageSize=20", "wanted/cutoff?page=1&pageSize=20", "history?page=1&pageSize=20",
    "queue?page=1&pageSize=20", "queue/status", "queue/details", "blocklist?page=1&pageSize=20",
    "calendar", "artist/lookup?term=", "album/lookup?term=", "search?term=",
]


def prowlarr_probes(api: str) -> list[tuple[str, str, str, dict[str, str], bytes | None]]:
    """Prowlarr's edges: the shared ones that apply, its served feed, and
    the UI's reads."""
    key = {"X-Api-Key": API_KEY}
    json = {"X-Api-Key": API_KEY, "Content-Type": "application/json"}
    return [
        ("no-key", "GET", f"{api}/system/status", {}, None),
        ("wrong-key", "GET", f"{api}/system/status", {"X-Api-Key": "nope"}, None),
        ("key-in-query", "GET", f"{api}/system/status?apikey={API_KEY}", {}, None),
        ("bearer-key", "GET", f"{api}/system/status", {"Authorization": f"Bearer {API_KEY}"}, None),
        ("unknown-route", "GET", f"{api}/nosuchthing", key, None),
        ("unknown-id", "GET", f"{api}/indexer/999999", key, None),
        ("id-not-a-number", "GET", f"{api}/indexer/abc", key, None),
        ("method-not-taken", "DELETE", f"{api}/system/status", key, None),
        ("delete-without-id", "DELETE", f"{api}/tag", key, None),
        ("search-by-id", "GET", f"{api}/search/1", key, None),
        ("head", "HEAD", f"{api}/system/status", key, None),
        ("preflight", "OPTIONS", f"{api}/indexer", {"Origin": "http://example.invalid", "Access-Control-Request-Method": "GET"}, None),
        ("gzip", "GET", f"{api}/indexer", {**key, "Accept-Encoding": "gzip"}, None),
        ("trailing-slash", "GET", f"{api}/tag/", key, None),
        ("upper-case-path", "GET", f"{api.upper()}/TAG", key, None),
        ("not-json", "POST", f"{api}/command", json, b"{not json"),
        ("empty-body", "POST", f"{api}/command", json, b""),
        ("form-body", "POST", f"{api}/command", {**key, "Content-Type": "application/x-www-form-urlencoded"}, b"name=ApplicationIndexerSync"),
        ("command-no-name", "POST", f"{api}/command", json, b"{}"),
        ("command-unknown", "POST", f"{api}/command", json, b'{"name":"Nope"}'),
        ("command-get-missing", "GET", f"{api}/command/999999", key, None),
        ("command-cancel-missing", "DELETE", f"{api}/command/999999", key, None),
        ("search-invalid", "POST", f"{api}/search", json, b'{"guid":"","indexerId":0}'),
        ("feed-caps-no-key", "GET", "/1/api?t=caps", {}, None),
        ("feed-caps", "GET", f"/1/api?t=caps&apikey={API_KEY}", {}, None),
        ("feed-unknown-indexer", "GET", f"/999/api?t=caps&apikey={API_KEY}", {}, None),
        ("download-no-link", "GET", f"/1/download?apikey={API_KEY}", {}, None),
        ("ping", "GET", "/ping", {}, None),
        ("root", "GET", "/", {}, None),
        ("login-page", "GET", "/login", {}, None),
        ("initialize", "GET", "/initialize.json", {}, None),
        ("unbound-page", "GET", f"{api}/history?page=x", key, None),
        ("unbound-page-size", "GET", f"{api}/log?pageSize=x", key, None),
        ("unbound-bool-blank", "GET", f"{api}/history?eventType=&page=1", key, None),
    ] + [
        (f"accept-{accept}-{name}", method, path, {**headers, "Accept": accept}, body)
        for accept in ("application/xml", "text/html", "text/json", "text/*")
        for name, method, path, headers, body in [
            ("system-status", "GET", f"{api}/system/status", key, None),
            ("tag", "GET", f"{api}/tag", key, None),
            ("config-host", "GET", f"{api}/config/host", key, None),
            ("not-json", "POST", f"{api}/tag", json, b"{not json"),
            ("ping", "GET", "/ping", {}, None),
        ]
    ] + [(f"ui-{path}", "GET", f"{api}/{path}", key, None) for path in PROWLARR_UI_GETS]


def probes(api: str, app: str) -> list[tuple[str, str, str, dict[str, str], bytes | None]]:
    """The edges: `(name, method, path, headers, body)`."""
    if app == "prowlarr":
        return prowlarr_probes(api)
    key = {"X-Api-Key": API_KEY}
    json = {"X-Api-Key": API_KEY, "Content-Type": "application/json"}
    # The resource a library is made of, and the name of the calendar feed.
    item, feed = {"sonarr": ("series", "Sonarr"), "radarr": ("movie", "Radarr"), "lidarr": ("artist", "Lidarr")}[app]
    feed_version = "v1" if app == "lidarr" else "v3"
    extra = [(f"ui-{path}", "GET", f"{api}/{path}", key, None) for path in LIDARR_UI_GETS] if app == "lidarr" else []
    return [
        ("no-key", "GET", f"{api}/system/status", {}, None),
        ("wrong-key", "GET", f"{api}/system/status", {"X-Api-Key": "nope"}, None),
        ("key-in-query", "GET", f"{api}/system/status?apikey={API_KEY}", {}, None),
        ("bearer-key", "GET", f"{api}/system/status", {"Authorization": f"Bearer {API_KEY}"}, None),
        ("unknown-route", "GET", f"{api}/nosuchthing", key, None),
        ("unknown-id", "GET", f"{api}/{item}/999999", key, None),
        ("id-not-a-number", "GET", f"{api}/{item}/abc", key, None),
        ("method-not-taken", "DELETE", f"{api}/system/status", key, None),
        ("head", "HEAD", f"{api}/system/status", key, None),
        ("preflight", "OPTIONS", f"{api}/{item}", {"Origin": "http://example.invalid", "Access-Control-Request-Method": "GET"}, None),
        ("gzip", "GET", f"{api}/{item}", {**key, "Accept-Encoding": "gzip"}, None),
        ("trailing-slash", "GET", f"{api}/tag/", key, None),
        ("upper-case-path", "GET", f"{api.upper()}/TAG", key, None),
        ("not-json", "POST", f"{api}/command", json, b"{not json"),
        ("empty-body", "POST", f"{api}/command", json, b""),
        ("form-body", "POST", f"{api}/command", {**key, "Content-Type": "application/x-www-form-urlencoded"}, b"name=RssSync"),
        ("command-no-name", "POST", f"{api}/command", json, b"{}"),
        ("command-unknown", "POST", f"{api}/command", json, b'{"name":"Nope"}'),
        ("release-grab-invalid", "POST", f"{api}/release", json, b'{"guid":"","indexerId":0}'),
        ("release-grab-uncached", "POST", f"{api}/release", json, b'{"guid":"nope","indexerId":1}'),
        ("release-push-invalid", "POST", f"{api}/release/push", json, b'{"title":""}'),
        ("queue-delete-missing", "DELETE", f"{api}/queue/123456", key, None),
        ("queue-grab-missing", "POST", f"{api}/queue/grab/123456", json, b""),
        ("command-get-missing", "GET", f"{api}/command/999999", key, None),
        ("command-cancel-missing", "DELETE", f"{api}/command/999999", key, None),
        ("ping", "GET", "/ping", {}, None),
        ("root", "GET", "/", {}, None),
        ("login-page", "GET", "/login", {}, None),
        ("initialize", "GET", "/initialize.json", {}, None),
        ("feed-no-key", "GET", f"/feed/{feed_version}/calendar/{feed}.ics", {}, None),
    ] + extra + [
        # A query value a paged list cannot bind (issues #64, #66): a 400 in
        # plain JSON, where a body's refusal says `problem+json`.
        (f"unbound-{name}", "GET", f"{api}/{path}", key, None)
        for name, path in [
            ("page", "history?page=x"),
            ("page-size", "log?pageSize=x"),
            ("sort-direction", "wanted/missing?sortDirection=5"),
            ("bool", "wanted/cutoff?monitored=1"),
            ("bool-blank", "history?eventType=&page=1"),
            ("ids", f"queue?{item}Ids=x"),
            ("protocol", "queue?protocol=3"),
            ("status", "queue?status=x"),
            ("protocols", "blocklist?protocols=1,2"),
            ("exclusions", {"sonarr": "importlistexclusion/paged", "radarr": "exclusions/paged", "lidarr": "importlistexclusion"}[app] + "?page=x"),
        ]
    ] + [
        # What the same lists take: blank where nullable, hex, names in any case.
        (f"bound-{name}", "GET", f"{api}/{path}", key, None)
        for name, path in [
            ("history", "history?page=&pageSize=0x2&sortDirection=1"),
            ("queue", "queue?protocol=&status=Queued&status=1,2"),
            ("wanted", "wanted/missing?monitored=%20FALSE%20&sortDirection=default"),
        ]
    ] + [
        # Content negotiation (issue #41): Radarr 7's actions that answer an
        # `IResult` are JSON whatever the `Accept`, `/ping` included; those
        # that stay MVC (`config/host`, `queue/status`) and model binding's
        # refusal answer 406. Sonarr 4 negotiates every one, and writes
        # `text/json` where an action has no `[Produces]` (`config/host`,
        # `config/naming`; issue #62).
        (f"accept-{accept}-{name}", method, path, {**headers, "Accept": accept}, body)
        for accept in ("application/xml", "text/html", "text/json", "text/*")
        for name, method, path, headers, body in [
            ("system-status", "GET", f"{api}/system/status", key, None),
            ("tag", "GET", f"{api}/tag", key, None),
            ("config-host", "GET", f"{api}/config/host", key, None),
            ("config-naming", "GET", f"{api}/config/naming", key, None),
            ("queue-status", "GET", f"{api}/queue/status", key, None),
            ("not-json", "POST", f"{api}/tag", json, b"{not json"),
            ("ping", "GET", "/ping", {}, None),
        ]
    ]


def golden_gets(requests: Path) -> list[tuple[str, str, str, dict[str, str], bytes | None]]:
    out = []
    for line in requests.read_text().splitlines():
        parts = line.split()
        if len(parts) < 3 or line.startswith("#") or parts[1] != "GET" or "{id:" in parts[2]:
            continue
        name, _, path = parts[:3]
        headers = {} if name.startswith(("noauth", "session")) or "apikey=" in path else {"X-Api-Key": API_KEY}
        out.append((name, "GET", path, headers, None))
    return out


def comparable_headers(base: str, response: http.client.HTTPResponse) -> dict[str, str]:
    """An answer's headers without what names the server it came from."""
    headers = {k.lower(): v for k, v in response.getheaders()}
    # A redirect names the server it came from: each its own.
    if "location" in headers:
        headers["location"] = headers["location"].replace(base.rstrip("/"), "<base>")
    # A list of header names, which have no case.
    if "vary" in headers:
        headers["vary"] = headers["vary"].lower()
    return headers


def ask(base: str, method: str, path: str, headers: dict[str, str], body: bytes | None):
    url = urllib.parse.urlsplit(base)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
    try:
        conn.request(method, path, body=body, headers=headers)
        response = conn.getresponse()
        response.read()
        return response.status, comparable_headers(base, response)
    finally:
        conn.close()


def confinement_problem(base: str, api: str) -> str | None:
    """Why Unarr's Prowlarr is not confined to the mock
    (`scripts/confine-to-mock.py`), or None. The golden list's searches
    would otherwise reach the fixture's real indexers."""
    spec = importlib.util.spec_from_file_location("confine_to_mock", Path(__file__).with_name("confine-to-mock.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    url = urllib.parse.urlsplit(base)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
    try:
        conn.request("GET", f"{api}/config/host", headers={"X-Api-Key": API_KEY})
        response = conn.getresponse()
        body = response.read()
        if response.status != 200:
            return f"config/host answered {response.status}"
        return module.check(json.loads(body))
    finally:
        conn.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--original", required=True, help="base URL of the original")
    parser.add_argument("--unarr", required=True, help="base URL of Unarr")
    parser.add_argument("--requests", type=Path, help="a golden request list; its GET lines are replayed")
    parser.add_argument("--api", help="the API's prefix: /api/v3, /api/v1 for Prowlarr")
    parser.add_argument("--app", choices=["sonarr", "radarr", "prowlarr", "lidarr"], default="radarr", help="whose routes the probes ask for")
    args = parser.parse_args()
    args.api = args.api or ("/api/v1" if args.app in ("prowlarr", "lidarr") else "/api/v3")

    if args.app == "prowlarr":
        problem = confinement_problem(args.unarr, args.api)
        if problem:
            print(f"refused: Unarr's Prowlarr at {args.unarr} is not confined to the mock: {problem}. "
                  "Run scripts/confine-to-mock.py on its copy before the import.", file=sys.stderr)
            return 2

    cases = probes(args.api, args.app)
    if args.requests:
        cases += golden_gets(args.requests)
    different = deliberate = 0
    for name, method, path, headers, body in cases:
        try:
            want_status, want = ask(args.original, method, path, headers, body)
            got_status, got = ask(args.unarr, method, path, headers, body)
        except OSError as e:
            print(f"{name}: {method} {path}: {e}")
            different += 1
            continue
        problems = []
        if want_status != got_status:
            problems.append(("status", f"status {want_status} -> {got_status}"))
        for header in COMPARED:
            if want.get(header) != got.get(header):
                problems.append((header, f"{header}: {want.get(header)!r} -> {got.get(header)!r}"))
        for header in PRESENCE:
            if (header in want) != (header in got):
                problems.append((header, f"{header}: {'present' if header in want else 'absent'} -> {'present' if header in got else 'absent'}"))
        if problems:
            kept = all((path.split("?")[0], header) in DELIBERATE for header, _ in problems)
            deliberate += kept
            different += not kept
            print(f"{name}: {method} {path}{' (deliberate)' if kept else ''}")
            for _, problem in problems:
                print(f"    {problem}")
    print(f"{len(cases)} requests, {different} with a difference (original -> Unarr), {deliberate} more with a deliberate one")
    return 1 if different else 0


if __name__ == "__main__":
    sys.exit(main())
