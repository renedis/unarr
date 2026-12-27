<p align="center">
  <img src="docs/logo/unarr.svg" alt="Unarr logo" width="160">
</p>

# Unarr

[![Latest release](https://img.shields.io/github/v/release/unarr-hq/unarr?label=release&color=6f42c1)](https://github.com/unarr-hq/unarr/releases/latest)
[![Sonarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fmain%2Fupstream%2Fsonarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Sonarr&color=007d9e)](https://github.com/Sonarr/Sonarr/releases)
[![Radarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fmain%2Fupstream%2Fradarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Radarr&color=9a6c00)](https://github.com/Radarr/Radarr/releases)
[![Lidarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fmain%2Fupstream%2Flidarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Lidarr&color=00804a)](https://github.com/Lidarr/Lidarr/releases)
[![Prowlarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fmain%2Fupstream%2Fprowlarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Prowlarr&color=c95500)](https://github.com/Prowlarr/Prowlarr/releases)<br>
[![CI](https://github.com/unarr-hq/unarr/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/unarr-hq/unarr/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

Unarr brings Sonarr, Radarr, Lidarr and Prowlarr together in one small
Rust binary: the same APIs and the official web UIs, with your existing
databases imported at first start, so the tools around them keep working
unchanged. Each application runs inside it as a *personality*, with its
own port, database, settings and API key. The name reads as *un arr*,
Italian for "one arr": four in one.

It needs a fraction of the memory, at rest:

| | Originals | Unarr | Less |
|---|--:|--:|--:|
| Sonarr and Radarr | 523 MiB | 42 MiB | 92 % |
| Sonarr, Radarr and Prowlarr | 693 MiB | 52 MiB | 92 % |
| Lidarr | 252 MiB | 29 MiB | 88 % |
| All four | 960 MiB | 57 MiB | 94 % |

In daily use, with all four at work, it uses 85 to 175 MiB.

It answers faster, too. The slowest of a hundred calls to the lists of the
web UI:

| | Originals | Unarr | Less |
|---|--:|--:|--:|
| Sonarr's series | 333 ms | 86 ms | 74 % |
| Radarr's movies | 375 ms | 10 ms | 97 % |
| Radarr's collections | 118 ms | 3.5 ms | 97 % |
| A page of Radarr's history | 55 ms | 23 ms | 58 % |

## Getting started

The image is `ghcr.io/unarr-hq/unarr`, for amd64, arm64 and armv7.

| Tag | Version |
|---|---|
| `latest` | Latest stable release (recommended) |
| `latest-full` | The same, with the tools for custom scripts |
| `x.y.z`, `x.y.z-full` | A specific release, e.g. `0.5.0` |
| `main`, `main-full` | Development build |

The standard image is distroless: Unarr alone, without a shell. The `-full`
image is based on Debian 13 (trixie).

Choose a `-full` image if you run custom scripts: it adds `bash`, `curl`,
`jq`, `python3` and `ffmpeg`. It is larger: about 240 MB to download, instead
of 26.

Each personality listens on the usual port of its application, read
from its `config.xml`: Sonarr 8989, Radarr 7878, Lidarr 8686, Prowlarr 9696
by default. `/config` holds Unarr's own data, one folder per personality.
The container runs as user 65532: when `/config` is a host folder, set
`user:` to its owner.

### ffprobe and fpcalc

The `-full` image includes both: skip this step and remove their two lines
from the examples below. With the standard image, download a static build of
each, make it executable and put it next to your compose file:

- `ffprobe` reads the video and audio details of your files:
  [static build](https://johnvansickle.com/ffmpeg/).
- `fpcalc` lets Lidarr identify music by its sound: static build for
  [amd64](https://github.com/acoustid/chromaprint/releases/tag/v1.6.0) or
  [arm64 and armv7](https://github.com/unarr-hq/unarr/releases/tag/fpcalc-1.6.0).

Unarr works without them, but skips those two things.

### A fresh install

Create the data folder first, so that it belongs to you and not to root
(Docker would create it as root, and Unarr could not write there):

```sh
mkdir unarr
```

```yaml
services:
  unarr:
    image: ghcr.io/unarr-hq/unarr:latest
    user: "1000:1000"            # owner of ./unarr
    environment:
      UNARR_PERSONALITIES: sonarr,radarr,lidarr,prowlarr
    ports:
      - "8989:8989"              # Sonarr
      - "7878:7878"              # Radarr
      - "8686:8686"              # Lidarr
      - "9696:9696"              # Prowlarr
    volumes:
      - ./unarr:/config
      - ./ffprobe:/usr/local/bin/ffprobe:ro   # not needed with latest-full
      - ./fpcalc:/usr/local/bin/fpcalc:ro     # not needed with latest-full
      - /data:/data              # your media and downloads
    restart: unless-stopped
```

If you don't want one of them, remove it from `UNARR_PERSONALITIES`, and
its port from `ports`.

### Moving from Sonarr, Radarr, Lidarr and Prowlarr

Unarr imports each original at its first start: the database
(`sonarr.db`, `radarr.db`, `lidarr.db`, `prowlarr.db`) and `config.xml`, with the port,
URL base, API key, login and authentication settings. It copies the
posters in `MediaCover`, and Prowlarr's `Definitions/` and
`Definitions/Custom/`, into its own folder. It opens the original's
database read-only and changes none of its data.

1. Stop the originals. Back up their config folders.
2. Mount each config folder, and your media and downloads at the same
   paths the originals saw: the imported root folders and download client
   paths are used as they are. The config folders can be mounted
   read-only (`:ro`).
3. Create `./unarr` (as above) and start Unarr:

   ```yaml
   services:
     unarr:
       image: ghcr.io/unarr-hq/unarr:latest
       user: "1000:1000"
       environment:
         UNARR_PERSONALITIES: sonarr,radarr,lidarr,prowlarr
         # can be removed after the first start
         UNARR_IMPORT_FROM: /import/sonarr,/import/radarr,/import/lidarr,/import/prowlarr
       ports:
         - "8989:8989"
         - "7878:7878"
         - "8686:8686"
         - "9696:9696"
       volumes:
         - ./unarr:/config
         - ./ffprobe:/usr/local/bin/ffprobe:ro   # not needed with latest-full
         - ./fpcalc:/usr/local/bin/fpcalc:ro     # not needed with latest-full
         - /data:/data
         # these four can be removed after the first start
         - ./sonarr:/import/sonarr:ro
         - ./radarr:/import/radarr:ro
         - ./lidarr:/import/lidarr:ro
         - ./prowlarr:/import/prowlarr:ro
       networks:
         media:
           aliases: [sonarr, radarr, lidarr, prowlarr]
       restart: unless-stopped
   networks:
     media:
       external: true             # the network your other containers use
   ```

   Each personality takes the folder that holds its database. A folder
   without one stops the start with a message, rather than starting blank.
4. Open the web UIs and log in as before.
5. Once the first start has imported them, the `/import/...` mounts and
   `UNARR_IMPORT_FROM` can be removed from the compose file: Unarr keeps
   its own copy in `./unarr` and reads only that. Left in place, they do
   no harm. Keep the originals' folders on the host: they are the way
   back.

What keeps working unchanged: every client that has an original's API key
and address, such as Prowlarr, Bazarr, Recyclarr, Unpackerr and Cleanuparr.
The aliases keep the host names (`sonarr`, `radarr`, `lidarr`, `prowlarr`)
your other containers already use, on the network they share.

Clients that reach the originals by address rather than by name:

- **The same host, the ports published**: nothing changes. Unarr publishes
  the same four ports; stop the originals first, or the ports are taken.
- **The originals on different hosts, or each with its own IP** (macvlan,
  VMs): Unarr has one address. Point those clients at it, or give Unarr the
  address the most used one had. Prowlarr holds addresses too: in
  *Settings → Apps*, set each app's server and *Prowlarr Server* to Unarr's,
  and the next sync gives the apps' indexers the new one.
- **A reverse proxy with a name per app**: the clients keep the names; point
  each name at Unarr's port for that app.

**The way back**: stop Unarr and start the original on its own folder,
whose data Unarr has not changed. The original does not know what Unarr
did meanwhile (grabs, imports, new series or movies, changed settings).

[docs/configuration.md](docs/configuration.md) lists every option and
variable, the originals' environment overrides, the log files and the
health check.

## Major features

- The official web UIs, with every settings page, and the same APIs.
- Indexer search with the originals' qualities, profiles and custom formats.
- Download clients: SABnzbd, NZBGet, qBittorrent, Transmission.
- Automatic import and renaming of completed downloads.
- Notifications: Discord, email, Telegram, webhook.
- Library updates in Plex, Emby and Jellyfin.
- [Custom scripts](docs/configuration.md#custom-scripts) in all four
  applications, with the same events and variables as the originals.
- Import lists: Simkl, plus IMDb and TMDb for Radarr.
- Prowlarr's indexers, FlareSolverr, proxies, and sync with Sonarr, Radarr
  and Lidarr.
- Fewer requests to your indexers: a search repeated within 15 minutes is
  answered from memory.
- A [backlog search](docs/configuration.md#backlog-search) that looks for
  missing episodes, movies and albums a little at a time.
- Backup and restore, including backups made by the originals.

### What it does not do

- Other download clients, notifications and import lists (Trakt, Plex, RSS).
  If you have one set up, it is kept but does nothing.
- Metadata files for Kodi or Emby.
- The *Import Using Script* setting.
- HTTPS (use a reverse proxy) and OIDC sign-in.
- Languages other than English.
- PostgreSQL.
- Updating itself: pull the new image instead.
- Lidarr's plugins, lyrics and other extra files, and tag writing for
  formats other than FLAC and MP3.

## Contribute

Report bugs and questions in [GitHub issues](https://github.com/unarr-hq/unarr/issues).

For a difference from the original, attach:

- Unarr's version (*Package Version* in System > Status, or the image
  tag) and the personality;
- what you did, what the original does, what Unarr does;
- the request and the answer when an API client is involved;
- the log at debug or trace level (`/config/<personality>/logs/` in the
  image).

Remove API keys, passwords, host names and paths first. Do not attach a
database or `config.xml`: they hold credentials.

## Support

Unarr is free and built on the work of the Sonarr, Radarr, Lidarr and
Prowlarr teams. If it is useful to you, please donate to them:

<p>
  <a href="https://sonarr.tv/donate"><img src="docs/support/donate-sonarr.png" alt="Donate to Sonarr" height="40"></a>
  <a href="https://radarr.video/donate"><img src="docs/support/donate-radarr.png" alt="Donate to Radarr" height="40"></a>
  <a href="https://lidarr.audio/donate"><img src="docs/support/donate-lidarr.png" alt="Donate to Lidarr" height="40"></a>
  <a href="https://prowlarr.com/donate"><img src="docs/support/donate-prowlarr.png" alt="Donate to Prowlarr" height="40"></a>
</p>

## Development

Unarr is written in Rust. `make ui` fetches the official web UIs and
Prowlarr's indexer definitions at the pinned versions; `make check` runs
formatting, clippy and the tests, as CI does. See
[docs/development.md](docs/development.md) for the other targets.

## License

[GPL-3.0-or-later](LICENSE). Unarr reuses code from the GPL-licensed
Sonarr, Radarr, Lidarr and Prowlarr projects where it makes sense.

Unarr is not affiliated with Sonarr, Radarr, Lidarr, Prowlarr or the
Servarr team. The embedded web UIs are their builds and carry their names
and logos.
