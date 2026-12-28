# Changelog

Unarr's own versions, newest first. Unarr's version is not the version of
the originals it answers as: `system/status` reports the original's in
`version`, which clients branch on, and Unarr's in `packageVersion`.

Each entry says what that version promises: the originals it answers as, the
database levels it imports, the clients it was verified with. A new pin of
an original (issue #9) is an entry of its own. How a version is cut:
`docs/releasing.md`.

## Unreleased

**Fixed**

- Radarr and Lidarr: the auto tagging rules are applied. They could be made
  and edited, but no movie or artist ever got its tags. Radarr applies them
  when a movie is added, saved, edited in bulk or refreshed, Lidarr when an
  artist is refreshed, as the originals. *Differs* from the originals when
  everything is refreshed: the rules see the new metadata, not that of before
  the refresh.
- Sonarr: when a refresh changes the tags of a series, the auto tagging rules
  are applied once more, as in the original (and in Radarr): a rule that looks
  at a tag another rule just gave counts at once, not at the next refresh.
- Lidarr: after a scheduled refresh the dates of the files are set and the new
  albums searched for every artist, not only for those that were refreshed.

## 0.5.1 — 2026-12-27

**Fixed**

- Sonarr, Radarr and Lidarr: Cleanuparr can start a search again after it
  removes a download. Its request was refused with an error 400.
- Sonarr, Radarr, Lidarr and Prowlarr: a command sent to the API is read as
  the originals read it, its names in any case. A value of another type is
  refused. *Differs* from the originals in the refusal: 400, not 500.

## 0.5.0 — 2026-12-26

**Before you upgrade**

- Sonarr, Radarr and Lidarr: a release profile with an invalid pattern now
  refuses every release it applies to, as in the originals. If nothing is
  grabbed any more, check your release profiles.
- Scripts that use the API: a request with a value of the wrong type is now
  refused, as in the originals.

**Fixed**

- Sonarr, Radarr, Lidarr and Prowlarr: a row of the original's database that
  cannot be read no longer stops the start (a series without the date it was
  added, a tag twice on a series, a pending release that is no JSON). Its bad
  value is read as empty or, if it cannot do without, the row is left out; the
  log names it.
- Sonarr, Radarr, Lidarr and Prowlarr: an original's database that lacks a
  column Unarr needs, as a later version's may, stops the import with the
  reason. In Lidarr the column's name was taken as the value of every row.
  So does a library in which no series or movie can be read.
- Sonarr, Radarr and Lidarr: when the root folder cannot be read, a rescan
  fails and keeps the files in the library. It forgot them.
- Sonarr, Radarr and Lidarr: moving an item to another disk moves its links
  and leaves alone what they lead to. The files of a linked folder were moved
  too. *Differs* from the originals, where the move fails on some links.
- Sonarr and Radarr: a path with a step up (`/tv/x/../Show`) no longer loses
  its files at a rescan.
- Sonarr and Radarr: *Clean Library* does nothing after an answer of an import
  list (Simkl, TMDb) that is not the one expected. It took it for an empty
  list. *Differs* from Radarr's original when `sync/activities` of Simkl is
  the one that cannot be read: nothing is cleaned even if other lists worked.
- Sonarr: a manual import that finds another file in its place has the series
  rescanned, so that this file enters the library.
- Radarr: `.mk3d` files are movies in a scan too. A rescan forgot them.
- Lidarr: an artist's path with two slashes, a dot step or a slash at the end
  no longer loses its files at a rescan. *Differs* from the original, which
  adds the same file twice.
- Lidarr: a rescan of all keeps the files of an artist whose folder is there
  but holds no music, and any rescan those in a folder that cannot be read.
  *Differs* from the original, which forgets the first unless it fails.
- Lidarr: a rescan of a folder with `_` or `%` in its name leaves the files of
  similar names alone. *Differs* from the original.
- Lidarr: *Manual Import* gives one file to all the tracks chosen, not to the
  first alone.
- Lidarr: *Unmapped Files, Add missing* and the scheduled scan add the artists and albums the library does not have.
- Prowlarr: a tag can be deleted. Every delete answered that the tag did not
  exist and kept it. A tag still used by an indexer, a notification, an
  indexer proxy or an application is refused, as in the original.
- Prowlarr: saving an indexer without its settings, or with a definition that
  does not exist, is refused and changes nothing. It was saved broken and
  could not be opened again. An indexer already broken that way stays in the
  list: delete it, or save it again with its definition. *Differs* from the
  original, whose whole list fails when a stored indexer names no definition.
- Sonarr, Radarr, Lidarr and Prowlarr: when the database cannot be read,
  deleting a tag reports the error, not that the tag does not exist.
- Sonarr, Radarr, Lidarr and Prowlarr: a save the original refuses is refused
  and changes nothing: a request that is not the resource it should be, a
  provider, a custom format or an auto tagging condition of an unknown kind,
  and a number too large. A value stored before is still read. *Differs*
  from the originals where they save what they then cannot read and answer
  500: here it is a 400 and nothing is saved.
- Sonarr, Radarr, Lidarr and Prowlarr: the limits of the originals are checked
  when saving, with their messages: priorities, download clients, quality
  profiles and sizes, metadata profiles, the language of the UI, conditions,
  remote paths, ports and trusted networks. Radarr, Lidarr and Prowlarr no
  longer take *Basic* as the authentication method, as the originals.
- Sonarr, Radarr, Lidarr and Prowlarr: the *Log Size Limit* is saved and
  followed. It was always 1 MB.
- Sonarr, Radarr, Lidarr and Prowlarr: a tag sent twice is saved once. A Sonarr
  series with a repeated or an unknown tag no longer fails with an error 500.
- Sonarr and Lidarr: the order sent with a delay profile is saved.
- Sonarr, Radarr, Lidarr and Prowlarr: deleting an id that cannot exist (0, a
  negative one, one too large) answers an error, as the originals.
- Sonarr, Radarr, Lidarr and Prowlarr: what a request sends is read as the
  originals read it, everywhere ([#244](https://github.com/unarr-hq/unarr/issues/244)).
  A value of another type (a text for a number, a fraction, an unknown name)
  is refused with the original's message and nothing is saved: it was saved as
  0, *off* or empty. A name in another case, a number written as a text, an
  option by its number and a comma after the last value are accepted: they
  were lost or refused.
- Sonarr, Radarr, Lidarr and Prowlarr: saving an indexer, a download client, a
  notification, an import list, a metadata consumer or a condition without its
  settings is refused. It was saved with the defaults, its address and its
  password gone. *Differs* from the originals, which answer 500.
- Sonarr, Radarr, Lidarr and Prowlarr: a text sent as null to a settings page
  keeps the setting. It was emptied.
- Sonarr, Radarr, Lidarr and Prowlarr: a custom filter without a name or a
  type, a quality without a title and a file without a quality are refused, as
  the originals. A tag without a label is too. *Differs* from Sonarr and
  Prowlarr, which answer 500.
- Sonarr: deleting a quality profile that does not exist answers 200, as in
  the original, not 404.
- Sonarr and Radarr: the terms of a release profile can be one text with
  commas, as in the originals. They were lost.
- Lidarr: the `profileId` sent with an album is not saved, as in the original.
- Sonarr, Radarr and Lidarr: the patterns of custom formats are read as .NET
  reads them. What the originals refuse is refused when saving, what they
  accept works. A stored pattern that cannot be read matches nothing and is
  named once in the log. *Differs*: a few letters that change length or
  shape with their case (`ſ`, `ς`) match in either case, an emoji counts as
  one character, and balancing groups, very large repeats and a reference to
  a group inside a lookbehind are saved but match nothing.
- Sonarr, Radarr and Lidarr: a release profile with an invalid pattern refuses
  every release it applies to, as the originals. It was ignored.
- Sonarr and Radarr: a release for an episode or a movie whose file is missing
  from the database is refused where the originals refuse it.
- Sonarr and Radarr: an imported series or movie keeps a tag that does not
  exist, which decides its delay and release profiles.
- Radarr and Prowlarr: a number the original does not know, in an imported
  database, no longer makes a movie available before its release nor an
  application synced.
- Sonarr, Radarr and Lidarr: a torrent whose seeders or peers are no whole
  number is left out, as in the originals. *Differs*: a feed that starts with
  a byte order mark is read.
- Prowlarr: an indexer whose account ended on 0001-01-01 is not searched. One
  VIP date that cannot be read no longer hides the warnings about the others.
  The average response time leaves out times that are no number.
- Sonarr: *System > Status* reports the series removed from TheTVDB.
- Sonarr, Radarr and Prowlarr: a query value that cannot be read is an error
  400 that names it. It was ignored. *Differs* in Prowlarr where the original
  answers 500 (`cat`, `ep`, `indexers`): those are still ignored.
- Sonarr and Radarr: a series, an episode, a movie or a movie file saved
  without an `id`, or with 0, is the one of the address.
- Sonarr and Radarr: *Manual Import* of a series or a movie whose folder is
  missing answers an error, as the originals.
- Sonarr, Radarr and Lidarr: a manual import of a file that is no longer there
  ends as failed. It ended as completed. *Differs*: the other files are
  imported, where the originals stop at the first one missing.
- Radarr: *Discover* leaves out the movies of lists that failed recently or
  whose settings are not valid.
- Sonarr, Radarr, Lidarr and Prowlarr: the folder browser shows hidden and
  linked folders and leaves out the ones the originals leave out.
- Lidarr and Prowlarr: `Location` names what was created, under `/api/v1`.
- Lidarr: the message of a finished NZBGet download gives the script's status.
  It said `{scriptStatus}`.
- Sonarr, Radarr, Lidarr and Prowlarr: the settings of an indexer, a download
  client, a notification, an import list, a metadata consumer, an application
  and a condition are read by their types too. A number for a host or a text
  for a switch is refused and nothing is saved: it was saved as it was sent.
  A number that cannot be read is 0, and a setting sent as null has its
  default, as in the originals. *Differs* from the originals in the refusal:
  400 with the setting's name, not 500.
- Prowlarr: an indexer saved with some of its settings has the defaults of the
  others, and a setting the indexer does not have is not saved.

## 0.4.0 — 2026-12-25

**Before you upgrade**

- *Email*, *Telegram* and *Emby / Jellyfin* connections run now. If you
  imported one, it starts sending messages and updating the library after
  this upgrade: turn the connection off first if you do not want that.

**New**

- Sonarr, Radarr, Lidarr and Prowlarr send email, for every event the
  originals send one for, with the same subjects and texts. The server's
  certificate is judged by *Certificate Validation*, as in the originals.
- Sonarr, Radarr, Lidarr and Prowlarr send Telegram messages, for every event
  the originals send one for, with the same texts, links, topic and silent
  mode. *Test* says which setting Telegram refused.
- Sonarr, Radarr and Lidarr update the library of Emby and Jellyfin after an
  import, a rename and a deletion, path mapping included, and send Emby's
  notifications. *Differs* from the originals: an item in the server's
  library whose TVDb, TMDb or TVmaze id is not a number is passed over; the
  originals stop there and update nothing.

**Changed**

- Answers to unusual requests match the originals': `page` and `pageSize`
  below one, dates that are not dates, ids that do not exist, a missing
  folder in *Manual Import* and in the file browser, an unknown task or log
  file. Most were a 200 or a plain 404 where the original answers 400, 404
  or 500 with a message of its own.
- What is saved or created is named in `Location`, as a whole URL (Radarr:
  a path).
- Deprecated actions say so in `Deprecation`.
- Radarr's `GET /credit` without a movie gives the proxied `url` of every
  portrait.
- History and blocklist sorted by anything but the date keep rows with the
  same value in the originals' order. Lidarr's history can be sorted by
  quality.
- A release name of up to 512 characters is parsed whatever its script. The
  limit counted bytes, so a Chinese name of 200 characters was not.

**Fixed**

- Radarr: *Clean Library* keeps the movies of a disabled import list. With
  *Remove*, disabling a list took its movies out of the library, and their
  files too when so set.
- Radarr: the calendar link's *Release Types* filter works, and a release is
  on its own day west of UTC, not on the day before.
- Radarr: *System > Health* reports an import list whose root folder is gone.
- Radarr: a released movie is refreshed until 30 days after its physical
  release, or 120 days after the cinemas; the digital release does not count.
- Radarr: the codec of an `xvid` file in lower case is `XviD`, not blank.
- Custom formats and release profiles with a look-behind that holds a word
  boundary, such as `(?<!\bweb[ ._-]?(dl|rip)?\b.*)-(EVO)\b`, matched when
  they should not, or did not when they should: the release got the wrong
  score. They match as in the originals.
- The languages and flags an indexer names are read as each application reads
  them. In Radarr, Arabic became Hindi and Brazilian Portuguese became
  Persian, *Internal* became *PTP Golden* and *Scene* became *PTP Approved*,
  so custom formats and profiles judged a release by the wrong ones.
- `GET /release` gives no `indexerFlags` for a usenet release, as the
  originals.
- Sonarr and Radarr rank releases by size in the originals' steps of 200 MB.
  Unarr rounded to the nearest step, so it could take another of two similar
  releases.
- Sonarr rejects a release that does not fit on the disk of a series whose
  folder is not made yet. Before, the check was skipped.
- The reasons for which a release is rejected come in the originals' order.
- Custom formats, release profiles and Prowlarr's definitions read a pattern
  as .NET does. A `[` within brackets was refused, so formats such as TRaSH's
  *Anime Dual Audio*, *Dual Audio Asian* and *Dubs Only* could not be saved;
  `[a-z-[aeiou]]`, `[a&&b]`, `\<` and `x{,3}` matched something else.
- Files and folders are handled as the originals handle them on Linux:
  - a folder that is a link counts as a folder. A season or a movie behind a
    link is no longer taken for deleted by a rescan, and a manual import, the
    folder list and the clean-up of empty folders see it too. A link that
    leads back to a folder above it is left alone;
  - the import of a file that is a link makes the link again in the library
    instead of copying the whole file;
  - paths that differ only in upper and lower case are two paths. Renaming a
    folder or a file from `Show` to `show` now does so; before, the database
    said `show`, the folder stayed `Show` and the files were lost from the
    library;
  - moving a series, a movie or an artist to a folder that has content adds
    to it instead of failing. When both paths lead to the same folder nothing
    is moved, where the originals delete its files;
  - a copied file keeps its date, a folder keeps its set-group-id bit when
    permissions are set with three digits, and an import leaves the date of
    the folder to the file system;
  - Sonarr's and Radarr's list of unmapped folders goes as deep as the folder
    format does (`{Series TitleFirstCharacter}/{Series Title}`), and
    Sonarr's has the hidden folders.
- A backup made by hand is kept. Unarr deleted the ones older than the
  retention whenever another was made by hand; the originals clean up only the
  scheduled ones.
- Sonarr does not delete a tag that a release profile still uses.
- Sonarr checks the folder permissions and the custom colon replacement before
  it saves them. In all three, empty folder permissions mean 755 again.
- Sonarr and Radarr refuse a root folder they cannot write to.
- A calendar or its feed asked for a tag that does not exist is an error. It
  was the calendar of everything.
- Prowlarr's statistics can be asked for a tag by its name.
- The list of tags names the auto tagging rules that look at a tag.
- Prowlarr sends a release of its own search to the download client as the
  original does. The file is fetched the way of the indexer, so a site that
  needs a login, or whose link is to a page, works. The client gets the
  indexer's seed ratio and seed time, and the category mapped to the release.
- In Prowlarr, a release that is gone, a page without its download link or
  capabilities that a typed search cannot get no longer switch the indexer off
  for a while, and a site that says how long to wait is left alone that long.
- Prowlarr accepts a qBittorrent without a category, or one that removes
  torrents at their share limit, and a SABnzbd category without job folders:
  it imports nothing, so they do not matter. *Test* checks the mapped
  categories, and makes them in qBittorrent.
- Sonarr, Radarr, Lidarr and Prowlarr read the date of a release in every
  way the originals do: without a time zone, with the month first, with
  AM or PM, and so on. Such a release was left out. A time zone in letters,
  such as `EST`, counts as UTC, as in the originals. A feed that names a
  `DOCTYPE` is read too.
  *Differs* from Sonarr 4, whose .NET is older: a year of two digits from 30
  to 49 is 20xx, and a comma may stand before the fraction of a second, as
  in Radarr.
- When the import of a file fails, a lesser file of the same episode or movie
  in the same download is no longer imported in its place (Sonarr, Radarr).
- Sonarr's custom formats on an *Indexer Flag* count when a download is
  imported, by itself or by hand, and not only when it is grabbed.
- Sonarr's *Season Pass*, the monitoring of a new series and *Clean Library*
  apply the auto tagging rules, as every other edit of a series does.
- *Clean Library* no longer passes over a series without an IMDb id because
  some list item has none either.
- A new root folder in the series editor, without moving the files, keeps
  only the series' own folder when one root folder lies within another.
- Media info that is too old for `{MediaInfo VideoDynamicRangeType}` or
  `{MediaInfo VideoDynamicRange}` is read again before Sonarr previews or
  does a rename. The name had no dynamic range before.
- Lidarr keeps a pending release of a better quality when a lesser one of
  the same album is grabbed. All of them went before, so the better release
  that waited for its delay never came.
- A release that Lidarr's RSS sync rejects takes only itself out of the
  pending ones, not the same title from another indexer.
- A pending release that waits for a download client keeps that reason in
  Lidarr's queue when a delay applies to it as well.
- With *Completed Download Handling* off, a finished download leaves Lidarr's
  queue.
- Lidarr's history names the indexer flags (`Freeleech`), and reads the
  names in an imported history. It wrote and read their number.

## 0.3.0 — 2026-12-24

**Before you upgrade**

- *Custom Script* connections run now. If you imported one, its script
  starts running after this upgrade: turn the connection off first if you do
  not want that. The standard image has no shell, so a shell script needs the
  `-full` image.
- Radarr does not run a script in `/usr/sbin`, `/usr/local/bin` or
  `/usr/local/sbin`: move it, for example under `/config`. It refuses these
  folders for a root folder, a movie and the recycling bin too.
- A connection whose settings are not valid is no longer used, for example a
  webhook with a space in its URL or a *Custom Script* that still has
  arguments. It stays in the list, and *Test* says what is wrong.

**New**

- Sonarr, Radarr, Prowlarr and Lidarr run custom scripts, for every event,
  with the original's variables. *Test*, the log and a health warning say so
  when a script cannot start. *Differs* from the originals: an event waits
  for its script 5 minutes at most, then goes on while the script keeps
  running; a script is stopped after 24 hours; at most 256 KB of what it
  prints is logged.
- A second image, with `-full` at the end of its tags (`latest-full`), adds
  `bash`, `curl`, `jq`, `python3`, `ffmpeg`, `ffprobe` and `fpcalc`: media
  info and Lidarr's fingerprints work without mounting anything.
- Radarr answers as 7.1.2.11103, with that release's web UI. It recognises
  H.266 (VVC), the *Encore* and *Redux* editions and a year inside a movie's
  title; commentary tracks do not count among a file's languages; ffprobe is
  stopped after five minutes on a file; TMDb user lists are read newest
  first; virtiofs mounts are shown in disk space; more secrets are hidden in
  the logs; housekeeping runs alone.
- Prowlarr answers as 3.2.1.5871, with that release's web UI. RuTracker,
  GazelleGames, XSpeeds, SpeedApp and NzbIndex have the release's categories;
  Toloka keeps the session a search brings; Slack webhook URLs are hidden in
  the logs; housekeeping runs alone. HD-Torrents and Secret Cinema can no
  longer be added as native indexers: stored ones still run, and a health
  warning asks to add them again.

**Fixed**

- Releases Radarr held back (a delay profile, a download client that could
  not be reached) are held back after the import too; they were skipped. A
  database imported before this version keeps the unreadable rows.
- Sonarr and Radarr: `history/since` answers a client that asks for a
  compressed response; the connection was dropped before the end.
- Sonarr, Radarr and Lidarr wait two seconds between two requests to the same
  indexer, as the originals do: a search of everything missing ran into the
  indexer's limit. *Differs*: Unarr's own Prowlarr is not waited for, because
  it spaces the requests itself.
- An indexer that answers 429 is left alone for as long as its `Retry-After`
  asks, and for an hour when it does not say. A long search goes back to it
  when the time is over.
- Sonarr, Radarr and Lidarr send the notifications of an import before the
  download is removed, so a script still finds the download's own files.
- Lidarr's manual import, and Sonarr's `DownloadedEpisodesScan` for a
  download it tracks, mark the download as imported and remove it at once.
- Sonarr and Radarr send *On Manual Interaction Required* for a finished
  download they did not grab and whose only file is rejected.
- Lidarr sends *On Album Delete* for each album of a deleted artist, and for
  an album a metadata refresh removes or merges; *System > Health* reports a
  failing connection that has only Lidarr's own events on; the message for an
  NZBGet it cannot reach is the original's.
- A torrent pushed to Radarr keeps its indexer flags; a release pushed to
  Lidarr with `"protocol": "torrent"` loses them, as in the original.
- Radarr and Lidarr refuse a system folder as the local path of a remote path
  mapping.
- In file names, Sonarr and Radarr write every audio and subtitle language as
  the originals do: Kannada is `[KN]`, not `[kan]`. A language without a
  two-letter code is in upper case, `[YUE]`, and Filipino is `[FIL]`.
- Prowlarr answers a command, tag, custom filter or app profile that does not
  exist with the original's error body and headers, and takes a `PUT` without
  an id in the path for applications, app profiles and indexer proxies too.
  In every application, the `Allow` of a 405 lists that `PUT`.

## 0.2.1 — 2026-12-21

- Lidarr's Discord messages for Application Update, Health Issue and
  Health Restored carry the instance name and Lidarr's logo, not
  Sonarr's; its webhook's Health and Application Update payloads include
  `applicationUrl`; its Discord, webhook and Plex tests answer with
  Lidarr's texts (#185).
- Lidarr: an artist that a metadata refresh removes is deleted as the
  original deletes it, its history with it and its folder to the recycle
  bin, and On Artist Delete is sent (#186).
- Sonarr: Manual Interaction Required is sent when a finished download
  cannot be imported, once per download, also to the connections without
  tags when the download matches no series; Plex is refreshed when a
  series is added; the Plex test's text for an unreachable server is the
  original's (#186).
- Prowlarr's Discord and webhook go out on Prowlarr's own HTTP client (its
  user agent, proxy and certificate settings), not Sonarr's; a failed grab
  notification is logged at Error, as the original (#186).
- Prowlarr runs the original's other health checks, so Health Issue and
  Health Restored are sent for them: ApplicationStatus,
  ApplicationLongTermStatus, IndexerProxyStatus, IndexerVIP,
  IndexerVIPExpired, IndexerCheck, Proxy, ApiKeyValidation, AllowedHosts
  (bind addresses left out, as the original does) and SystemTime (#186).
- Discord and webhook connections behave as the originals' (#186): the
  instance name follows each original's rule (Sonarr's starts or ends with
  the application's name, the others' contains it, case ignored); a Discord
  connection whose settings lack a field list sends the original's default
  fields; the Discord test names the application and its failure reads
  "Unable to post payload"; HTTP errors read
  `HTTP request failed: [404:NotFound] [POST] at [url]` and Prowlarr's
  webhook test wraps them once; ratings and audio channels keep their
  decimal ("8.0", "AC3 5.0"); bodies are indented; `dateAdded` drops
  trailing zeros; a redirect is not followed. Saving an instance name
  the original would replace is refused with its message ("Must start or
  end with Sonarr", "Must contain Radarr", "Must contain lidarr"). Radarr's
  and Lidarr's logs are cleansed with their own URL rules and Lidarr's
  Notifiarr path, and a failed notification's error never names the
  credentials of its URL.
- A restore of a backup that fails to open closes its database before the
  previous one is put back and reopened, where the two could race.
- **Differs from the originals**, by decision:
  - A Discord import of a file without media info, with the Codecs field
    chosen: the originals throw and send nothing; Unarr sends the embed
    without the Codecs field.
  - Webhook and Discord bodies list their keys sorted, where the originals
    write them in their classes' order. JSON gives the order no meaning,
    and keeping it would mean either `serde_json`'s `preserve_order` for
    the whole process, which changes the order of every API response, or
    rebuilding every payload with ordered types.

## 0.2.0 — 2026-12-21

- Radarr's six TMDb import lists (Company, Keyword, List, Person,
  Popular, User) are fetched, tested and synced as the original does,
  TMDb's sign-in for the user's lists included (#179). They used to pass
  their test untested and be skipped at each sync.

## 0.1.0 — 2026-12-20

The first version, cut after four weeks in daily use on the maintainer's
home server (issue #10).

**Answers as**

| Original | Version | Port | API | Web UI |
|---|---|--:|---|---|
| Sonarr | 4.0.20.3014 | 8989 | `/api/v3` | the release's, embedded |
| Radarr | 7.0.3.10918 | 7878 | `/api/v3` | the release's, embedded |
| Prowlarr | 3.1.0.5799 | 9696 | `/api/v1` | the release's, embedded, with the indexer definitions of `Prowlarr/Indexers` at `e33e63b` |
| Lidarr | 3.1.6.5079 | 8686 | `/api/v1` | the release's, embedded |

All four run in one process (`--personalities sonarr,radarr,prowlarr,lidarr`),
each with its own database, settings, API key and log files.

**Imports**, at a personality's first start (`--import-from`): `sonarr.db`
at migrations 196 to 240, `radarr.db` at 208 to 243, `prowlarr.db` at
37 to 44 and `lidarr.db` at 81, with their `config.xml`. An older level is refused; a newer one
is imported with a warning, its unknown columns ignored. The
original's data is never changed, and its folder can be mounted read-only
(a `-wal` or `-journal` left by an original not stopped cleanly is then
refused): going back is starting the original again, which does not know
what Unarr did meanwhile.

**Verified with**

- Recyclarr 8.8.1: its exchange with each original recorded, and Recyclarr
  itself run against Unarr (`make recyclarr`, `make recyclarr-radarr`).
- Prowlarr 3.0.2 and Bazarr 1.6.2, run against Unarr's Sonarr and Radarr
  on the maintainer's installation (#10): Prowlarr's indexer sync into
  both, Bazarr's reads and its SignalR feed. Their requests are also
  replayed in the tests.
- Unarr's Prowlarr: the sync into the original Sonarr 4.0.20.3014 and
  Radarr 7.0.3.10918 recorded and replayed, and into Unarr's own; run in
  place of the original on the maintainer's installation since 4 December,
  beside Sonarr and Radarr in one container (#12).
- Unarr's Lidarr: run in place of the original on the maintainer's
  installation since 10 December, beside the other three in one container
  (#13), where Prowlarr, Unpackerr and Cleanuparr ran against it.
  Prowlarr's sync recorded with the original Lidarr and replayed; the
  requests of Unpackerr, its import hook and Cleanuparr, written from
  their sources, recorded with the original Lidarr's answers and
  replayed.
- Download clients: NZBGet, qBittorrent and a qBittorrent-compatible client
  replayed from exchanges recorded on the maintainer's installation;
  SABnzbd 4.2.2 and Transmission 4.0.5 replayed from exchanges recorded
  with the original Sonarr and Radarr in a container (the grab, the queue,
  an import, a failure and the removals; SABnzbd's news server a stand-in).
  Not recorded: SABnzbd's repair and unpacking, Transmission with a
  password, a magnet link, Transmission before 4.0.
- Notifications: Discord, the webhook and Plex (a library update, and the
  daily ping to plex.tv that keeps the token alive). Plex's *Authenticate
  with Plex.tv* and its *Server* menu, recorded on both originals and
  served against a mock plex.tv: the PIN, the sign-in page and the token
  as theirs, the server list from a resources list built from plex.tv's
  documented shape (no account's list recorded).

**Differs from the originals**, by decision or not yet done:
`docs/audit/7-triage.md` lists every row, and `docs/DESIGN.md` section 21
the decisions with their options. In short: import scripts are not run
(a health warning says so), the hub is served over WebSockets only, the UI
is in English only, allowed hosts and trusted networks apply without a
restart, a backup download is never kept by a cache (the originals let one
keep it a year), notifications other than Discord, the webhook and Plex keep
their settings and send nothing. Lidarr does not import extra files
(lyrics and the like), run `DownloadedAlbumsScan`, add the artists a scan
finds, write tags other than FLAC and MP3, or load plugins
(`docs/phase-6-lidarr.md`). Prowlarr keeps an indexer's answer to a
search for 15 minutes (`--search-cache-minutes`, 0 turns it off) and
answers the same search from it: a release published meanwhile shows up
once the answer expires (`docs/DESIGN.md`, section 21.15). Sonarr, Radarr and Lidarr can search
their backlog one item at a time by default (more with
`UNARR_<APP>_BACKLOG_COUNT`), a task of Unarr's own that the
originals do not have, on by default at one search a day per application
(`UNARR_<APP>_BACKLOG_MINUTES=1440`, `UNARR_<APP>_BACKLOG_COUNT=1`; `0`
minutes turns it off, and it is then absent from System > Tasks;
`docs/configuration.md`, #138). Towards indexers, download clients and
notification targets each personality sends the pinned original's user
agent, `Sonarr/4.0.20.3014 (ubuntu 24.04)`, `Radarr/7.0.3.10918 (ubuntu
24.04)`, `Prowlarr/3.1.0.5799 (ubuntu 24.04)` or `Lidarr/3.1.6.5079 (ubuntu
24.04)`, as it already did towards the Servarr metadata servers: indexers
and Prowlarr see the application Unarr replaces (`docs/DESIGN.md`, section
21.13). An interactive search, Prowlarr's own or one of Unarr's Sonarr, Radarr
and Lidarr (whose requests to a Prowlarr of the same process say so with
`X-Unarr-Interactive: true`), waits 15 s for a request to an indexer's
site, asks it once more, then leaves the indexer out failed, without
moving its back-off up, and shows the others' releases; the originals
wait 100 s for every search. An automatic search and RSS keep that wait,
and so do an indexer with its own Query Timeout and a FlareSolverr
proxy's solve (`docs/DESIGN.md`, section 21.17). Prowlarr keeps a
FlareSolverr solver's user agent with the indexer's cookies, so a
search after a restart sends the stored clearance with the user agent it
was issued for and is not challenged again; it expires with the cookies.
It is also kept under the host first asked when the site redirected
(to `www.`). The original forgets it at a restart (#155, `docs/DESIGN.md`,
section 21.18). Prowlarr sends one call at a time to each FlareSolverr
proxy (`UNARR_PROWLARR_FLARESOLVERR_CONCURRENCY`, default 1); the others
wait their turn within their own timeout, so the tagged indexers of one
search no longer open one solver browser each at once. The original sends
them all together (#157, `docs/DESIGN.md`, section 21.19). A
FlareSolverr solve that has started runs to its end even when the search
that asked gave up on its timeout, and its solution is kept: the indexer's
cookies and the solver's user agent, so its next search goes straight to
the site. The search still fails at its timeout. The original cancels the
call with the search and throws the clearance away (#165,
`docs/DESIGN.md`, section 21.21). Radarr does
not list *Clear Expired Cache* in System > Tasks: Unarr's Radarr has no
cache that expires, so the task had nothing to do; the row a database
imported from Radarr holds is removed at the first start. The original
runs it every 5 minutes (#151, `docs/DESIGN.md`, section 21.20).

**Fixed before the first version**: the Plex connection's *Authenticate
with Plex.tv* gave no token and its *Server* menu stayed empty, every
action answering `{}` (#16). Both work as in the originals now; a token
imported from them was never affected.

Radarr's *On Movie Added* and *On Movie Delete* sent nothing: Discord and
the webhook were not told, and Plex was not asked to refresh the folder of
a movie deleted with its files, so the movie stayed in Plex (On Deck
included) until Plex's own next scan. Both are sent as the original sends
them now, the webhook's `addMethod` and `movieFolderSize` included, as
recorded from Radarr 7.0.3.10918 (`tests/fixtures/radarr/golden-notifications`).

*On Application Update* sent nothing on either personality: Unarr is not
updated by the originals' updater, and nothing recorded the version a start
ran. Each database now keeps the versions it was started with
(`update_history`, schema 10 for `unarr-sonarr.db`, 2 for
`unarr-radarr.db`), and a start on another version than the last one tells
Discord and the webhook as the originals do ("Radarr updated from 0.1.0 to
0.2.0"). The versions are Unarr's own: the one the originals answer as
moves only with a new pin. The first start after this change records its
version and tells nobody.

Host settings saved in *Settings → General* (`PUT config/host`) were kept
in the database and never written to `config.xml`, even to the copy Unarr
wrote in its own folder: the file disagreed with the page, and a hand edit
of it was ignored for any setting ever saved (#141). A `config.xml` Unarr
wrote (marked by `.config.xml.unarr`) now takes the saved settings, as the
originals write theirs; the first start after this change moves those an
earlier build kept in the database into it. An original's `config.xml`
read in place is still never written.

Prowlarr's calls to a FlareSolverr indexer proxy (FlareSolverr or Byparr)
waited the 2 s turn of the proxy's host: when several indexers of a search
met a Cloudflare challenge, each further one reached the proxy 2 s after
the last (#147). The calls go at once now, as the original's do, whose
request to the proxy has no rate limit; each site's own requests keep
their turn.

**From a `main` build before `4600d61`**: Sonarr's "Backup Now" wrote its
backups under `Backups/scheduled`: listed as scheduled, and deleted by
the next scheduled backup once older than the retention (28 days unless
set). Move them to `Backups/manual`, where only a manual backup's
clean-up reaches them; Radarr's were already there.

**From a `main` build before #152**: the backlog search was off by
default, 10 items per run. An install that set nothing now gets the task
at its next start, its first run a day later; set
`UNARR_<APP>_BACKLOG_MINUTES=0` to keep it off. One that set only the
interval now searches 1 item per run, not 10; set
`UNARR_<APP>_BACKLOG_COUNT=10` to keep the old count.

**The project moved** to `github.com/unarr-hq/unarr`, and the image with
it: it is now `ghcr.io/unarr-hq/unarr`. Change the image name in your
compose file (`image: ghcr.io/unarr-hq/unarr:main`): the old
`ghcr.io/bateman/unarr` no longer receives updates.

**The image**: `ghcr.io/unarr-hq/unarr`, a static musl build on distroless,
for amd64, arm64 and armv7 (32-bit ARM, cross-compiled; issue #170), with
jemalloc as its allocator (musl's own served a fifth of the requests under
load: `docs/DESIGN.md`, section 21.6). On armv7, `ffprobe` is the `armhf`
build of John Van Sickle's static FFmpeg, and a static `fpcalc` is
published for it (`make fpcalc-armv7`, the release `fpcalc-1.6.0`).
