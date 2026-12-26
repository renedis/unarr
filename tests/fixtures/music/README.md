# Music clips

Lidarr's test clips (docs/phase-6-lidarr.md, decision 12): generated
chords, six seconds per track, mono, made by `make music-clips`
(`scripts/music-clips.py`: ffmpeg 6.1 encodes, mutagen 1.47.0 tags as
MusicBrainz Picard does). Nothing in them comes from a real recording. The
tags name a release of the fixture: Franz Ferdinand, "Remixes"
(`6157b318-…`, four tracks).

| Folder | Content |
|--------|---------|
| `tagged/` | The release whole: four MP3s (CBR 128, ID3v2.4 with `UFID` and the MusicBrainz `TXXX` frames). |
| `untagged/` | The same four tracks without tags. |
| `formats/` | Track 1 in every format the maintainer's library has: MP3 VBR (Xing) and ID3v2.3 (`TYER` and `TDAT`), FLAC 16 and 24 bit (Vorbis comments), WMA (ASF descriptors), WavPack (APEv2), M4A (AAC, MP4 freeform atoms). |
| `missing/` | One-second MP3s of artists and albums the Lidarr fixture does not have, one folder per album, tagged with MusicBrainz ids, with names alone, or to meet a failing server (issue #280, `golden-add-missing`). |

`tests/fixtures/lidarr/tags/` holds the original's reading of each folder
(`GET /api/v1/manualimport?folder=…&filterExistingFiles=false`, Lidarr
3.1.6 on the fixture, `{MUSIC}` standing for this folder). The exact bytes
depend on the encoders' versions: regenerate the clips and re-record those
answers together.
