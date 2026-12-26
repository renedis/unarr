"""Tests of scripts/compare-unusual-data.py: the classes, how the data is
planted (database, feeds, disk), how the answers are split and compared, the
known list. No server is started; no network. Run with `make test-scripts`
(part of `make check`)."""

from __future__ import annotations

import datetime
import importlib.util
import json
import os
import shutil
import sqlite3
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent
FIXTURES = SCRIPTS.parent / "tests" / "fixtures"

spec = importlib.util.spec_from_file_location("compare_unusual_data", SCRIPTS / "compare-unusual-data.py")
cud = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = cud
spec.loader.exec_module(cud)

NOW = datetime.datetime(2026, 1, 10, 12, 0, 0)
ARRS = cud.APPS[:3]


class Planted(unittest.TestCase):
    """Plants a scene in a copy of the fixture."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def stage(self, app: str, scene: str | None = None, port: int = cud.MOCK, part: int = 0) -> cud.Stage:
        db = self.folder / f"{len(list(self.folder.iterdir()))}.db"
        shutil.copyfile(FIXTURES / app / f"{app}.db", db)
        connection = sqlite3.connect(db)
        self.addCleanup(connection.close)
        stage = cud.Stage(app, connection, port, NOW)
        stage.round = part
        if scene:
            cud.SCENES[scene][0](stage)
        return stage


class Classes(unittest.TestCase):
    def test_every_case_has_a_name_of_its_own(self):
        lists = {"dates": cud.DATES + cud.DATES_ALONE, "sizes": cud.SIZES, "patterns": cud.PATTERNS, "texts": cud.PAYLOADS}
        for name, cases in lists.items():
            labels = [case[0] for case in cases]
            self.assertEqual(sorted(labels), sorted(set(labels)), name)

    def test_the_dates_that_were_missed_are_there(self):
        # What #253 found, and the limits.
        dates = {text for _, text in cud.DATES}
        for text in ("Fri, 10 Jan 2025 03:12:05", "Fri, 10 Jan 2025 03:12:05 EST", "0001-01-01T00:00:00Z", "9999-12-31T23:59:59Z", "Sun, 30 Feb 2025 03:12:05 +0000"):
            self.assertIn(text, dates)
        self.assertEqual({None, ""}, {text for _, text in cud.DATES_ALONE} & {None, ""})

    def test_a_size_and_its_neighbour(self):
        sizes = {size for _, size, _ in cud.SIZES}
        self.assertLessEqual({None, 0, -1, "zz", 2**31 - 1, 2**31, 2**63 - 1, 2**63}, sizes)


class Feeds(unittest.TestCase):
    def test_a_usual_release(self):
        root = ET.fromstring(cud.feed_xml(cud.item_xml(cud.Item("x"), "case001x", "A & B", 18989)))
        item = root.find("channel/item")
        self.assertEqual("A & B", item.findtext("title"))
        self.assertEqual(str(cud.USUAL_SIZE), item.find("enclosure").get("length"))
        self.assertIn("case001x", item.findtext("guid"))

    def test_what_is_none_is_left_out_and_empty_is_not(self):
        text = cud.item_xml(cud.Item("x", {"pubDate": None, "length": None, "title": ""}, {"size": None}), "case001x", "zz", 1)
        self.assertNotIn("pubDate", text)
        self.assertNotIn("length", text)
        self.assertNotIn('name="size"', text)
        self.assertIn("<title></title>", text)


class Disk(unittest.TestCase):
    def test_it_is_laid_and_read_back(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / cud.MARKER).touch()
            cud.lay(root, [("mode", "/tv/a", 0o500), ("file", "/tv/a/x.mkv", b"zz"), ("link", "/tv/broken", "/nowhere"), ("dir", "/tv/empty"), ("time", "/tv/a/x.mkv", cud.LONG_AGO)])
            tree = cud.tree(root)
            (root / "tv/a").chmod(0o700)
        self.assertEqual({"/tv", "/tv/a", "/tv/a/x.mkv", "/tv/broken", "/tv/empty"}, set(tree))
        self.assertEqual("link to /nowhere", tree["/tv/broken"])
        self.assertEqual("folder 500", tree["/tv/a"])
        self.assertTrue(tree["/tv/a/x.mkv"].startswith("file of 2 bytes") and tree["/tv/a/x.mkv"].endswith("dated long ago"))

    def test_a_loop_is_not_followed(self):
        with tempfile.TemporaryDirectory() as tmp:
            cud.lay(Path(tmp), [("dir", "/tv/a"), ("link", "/tv/a/loop", "../a")])
            self.assertEqual({"/tv", "/tv/a", "/tv/a/loop"}, set(cud.tree(Path(tmp))))

    def test_a_name_that_is_no_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / os.fsdecode(b"\xff.mkv")).touch()
            self.assertEqual(["/\\udcff.mkv"], [p.replace("\\xff", "\\udcff") for p in cud.tree(Path(tmp))])


class Planting(Planted):
    def test_both_sides_get_the_same(self):
        for app in ARRS:
            one, two = self.stage(app, "library"), self.stage(app, "library", port=cud.SECOND_MOCK)
            self.assertEqual(one.labels, two.labels, app)
            self.assertEqual(one.ids, two.ids, app)
            self.assertEqual([f[:2] for f in one.disk], [f[:2] for f in two.disk], app)

    def test_every_scene_has_cases_and_plants_only_what_is_there(self):
        for scene, (_, _, apps) in cud.SCENES.items():
            for app in apps:
                stage = self.stage(app, scene)
                if scene != "formats":  # its cases are created on the started servers
                    self.assertGreater(len(stage.labels), 0, f"{app} {scene}")
                for path in (f[1] for f in stage.disk):
                    self.assertTrue(path.startswith(tuple(f"/{d}" for d in cud.DISKS)), path)
                self.assertFalse([r[0] for r in stage.db.execute("SELECT Settings FROM Indexers") if "indexer.invalid" in r[0]], f"{app} {scene}")

    def test_an_item_is_whole_and_apart(self):
        for app in ARRS:
            stage = self.stage(app)
            slug = cud.clone_item(stage, "x")
            other = cud.clone_item(stage, "y")
            self.assertNotEqual(stage.ids[slug], stage.ids[other])
            table = {"sonarr": "Series", "radarr": "Movies", "lidarr": "Artists"}[app]
            path = stage.db.execute(f"SELECT Path FROM {table} WHERE Id = ?", (stage.ids[slug],)).fetchone()[0]
            self.assertIn(slug, path)

    def test_a_known_file_belongs_to_its_item(self):
        stage = self.stage("sonarr")
        h = cud.Home(stage, "x").file().known()
        owner = stage.db.execute("SELECT f.SeriesId, f.RelativePath FROM Episodes e JOIN EpisodeFiles f ON f.Id = e.EpisodeFileId WHERE e.Id = ?", (stage.ids[f"{h.slug}-1"],)).fetchone()
        self.assertEqual((h.id, h.first), owner)

    def test_the_rows_that_stop_a_start_have_a_round_of_their_own(self):
        first = self.stage("sonarr", "broken")
        for part in range(first.vars["rounds"]):
            broken = self.stage("sonarr", "broken", part=part).vars["broken"]
            self.assertTrue(len(broken) == 1 or not cud.NO_START & set(broken), broken)

    def test_the_download_client_and_the_feeds_are_the_mock(self):
        for app in ARRS:
            stage = self.stage(app, "queue", port=cud.SECOND_MOCK)
            for (settings,) in stage.db.execute("SELECT Settings FROM DownloadClients"):
                self.assertEqual(("127.0.0.1", cud.SECOND_MOCK), (json.loads(settings)["host"], json.loads(settings)["port"]))
            for (settings,) in stage.db.execute("SELECT Settings FROM Indexers"):
                self.assertTrue(json.loads(settings)["baseUrl"].endswith(".feeds"))

    def test_each_level_of_clean_library_has_a_round(self):
        for app in ("sonarr", "radarr"):
            rounds = self.stage(app, "queue").vars["rounds"]
            what = [self.stage(app, "queue", part=n).vars["what"] for n in range(1, rounds)]
            self.assertLessEqual(set(cud.LEVELS[app]), set(what))
            self.assertEqual(len(what), len(set(what)))


class Splitting(unittest.TestCase):
    def run_of(self, *bodies) -> cud.Run:
        stage = cud.Stage("sonarr", None, cud.MOCK, NOW)
        for label in ("one", "two"):
            stage.slug(label)
        run = cud.Run("sonarr", None, stage, (Path("/"), Path("/")), [])
        run.split("look", "/x", answers=tuple(cud.unusual.Answer(status, {}, body) for status, body in bodies))
        return run

    def test_each_item_goes_to_its_case(self):
        run = self.run_of((200, [{"t": "case001x"}, {"t": "case002x"}]), (200, [{"t": "case002x"}]))
        found = {label: s.values for (_, label), s in run.seen.items()}
        self.assertEqual([{"t": "N"}, cud.ABSENT], found["one"])
        self.assertEqual([{"t": "N"}, {"t": "N"}], found["two"])

    def test_a_failure_is_a_case_of_its_own(self):
        run = self.run_of((500, {"message": "zz"}), (200, []))
        differences = cud.differences_of(list(run.seen.values()))
        self.assertEqual(["the whole list"], [d.case.name for d in differences])
        self.assertTrue(differences[0].original.startswith("500"))

    def test_a_whole_number_is_the_same_with_and_without_its_point(self):
        run = self.run_of((200, [{"t": "case001x", "n": 0.0}]), (200, [{"t": "case001x", "n": 0}]))
        self.assertEqual([], cud.differences_of(list(run.seen.values())))


class Comparing(unittest.TestCase):
    def seen(self, a, b, label="x"):
        return [cud.Seen("look", label, "/x", cud.ANSWER, [a, b])]

    def test_a_number_is_not_true(self):
        self.assertEqual(1, len(cud.differences_of(self.seen({"a": 1}, {"a": True}))))

    def test_the_field_is_named(self):
        (d,) = cud.differences_of(self.seen({"a": 1, "b": 2}, {"a": 1, "b": 3}))
        self.assertEqual(("b", "b = 2", "b = 3"), (d.case.field, d.original, d.unarr))

    def test_only_what_repeats_counts(self):
        first = cud.differences_of(self.seen(1, 2) + self.seen(1, 2, "once"))
        self.assertEqual(["x"], [d.case.name for d in cud.repeated(first, cud.differences_of(self.seen(1, 2)))])

    def test_a_later_look_does_not_repeat_it(self):
        run = cud.Run("sonarr", None, cud.Stage("sonarr", None, 1, NOW), (Path("/"), Path("/")), [])
        for look, values in (("a", (1, 2)), ("b", (1, 2)), ("c", (1, 2))):
            run.note(look, "x", "", cud.ANSWER, values)
        cud.once_said(run, [("a", "b"), ("b", "c")])
        self.assertEqual([("a", "x")], list(run.seen))


class Known(unittest.TestCase):
    def test_the_data_has_entries_of_its_own(self):
        data = cud.unusual.known_entries("data")
        self.assertTrue(data)
        self.assertFalse([e for e in cud.unusual.known_entries("requests") if e in data])

    def test_a_wanted_difference_is_known_and_its_neighbour_is_not(self):
        entries = cud.unusual.known_entries("data")

        def date(label):
            return cud.differences_of([cud.Seen("search", label, "/release?episodeId=1", cud.DECISION, [{"publishDate": "1930-01-10T03:12:05Z"}, {"publishDate": "2030-01-10T03:12:05Z"}])])
        wanted, other = date("date: year of two digits, 30"), date("date: 1900")
        cud.unusual.apply_known(entries, "sonarr", wanted + other)
        self.assertTrue(wanted[0].known)
        self.assertFalse(other[0].known)
        again = date("date: year of two digits, 30")
        cud.unusual.apply_known(entries, "radarr", again)
        self.assertFalse(again[0].known)


class Tags(unittest.TestCase):
    def test_the_size_of_an_id3_tag_covers_its_frames(self):
        tag = cud.id3("Part 1", "Record", "Someone", 1, Artist="a-b")
        size = 0
        for byte in tag[6:10]:
            self.assertLess(byte, 128)
            size = size << 7 | byte
        self.assertEqual(b"ID3", tag[:3])
        self.assertEqual(len(tag), size + 10)


if __name__ == "__main__":
    unittest.main()
