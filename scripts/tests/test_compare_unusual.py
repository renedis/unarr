"""Tests of scripts/compare-unusual.py: how requests are altered, what is
left out of an answer, the known list, the grouping. Nothing is started; no
network. Run with `make test-scripts` (part of `make check`)."""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent

spec = importlib.util.spec_from_file_location("compare_unusual", SCRIPTS / "compare-unusual.py")
cu = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = cu
spec.loader.exec_module(cu)

PROBLEM = {"content-type": "application/problem+json; charset=utf-8"}
JSON = {"content-type": "application/json; charset=utf-8"}


def case(where: str = "days", name: str = "null", route: str = "/api/v3/config/ui/1", sent=None) -> cu.Case:
    return cu.Case(name, "PUT", route, route, where, b"{}", sent)


def refused(kind: str = "System.Int32", where: str = "days") -> cu.Answer:
    text = f"The JSON value could not be converted to {kind}. Path: $.{where} | LineNumber: 0 | BytePositionInLine: 50."
    return cu.Answer(400, PROBLEM, {"title": "One or more validation errors occurred.", "errors": {f"$.{where}": [text]}})


class Alterations(unittest.TestCase):
    def test_each_type_gets_the_values_of_the_others(self):
        names = lambda v: {n for n, _ in cu.value_alterations(v)}
        self.assertEqual(names(True), {"removed", "null", "text for a boolean", "boolean as text", "number for a boolean", "empty text"})
        self.assertEqual(names(5), {"removed", "null", "text for a number", "number as text", "boolean for a number", "fraction",
                                    "number 0", "number -1", "largest number", "number too large", "empty text"})
        self.assertEqual(names("x"), {"removed", "null", "unknown text", "number for a text", "boolean for a text", "only spaces",
                                      "spaces around", "empty text"})
        self.assertEqual(names([1]), {"removed", "null", "text for a list", "object for a list", "empty list", "unknown id in a list",
                                      "the same id twice", "empty text"})

    def test_an_enum_gets_its_other_names(self):
        enum = {"another valid name", "valid name in other case", "number of no member"}
        self.assertLessEqual(enum, {n for n, _ in cu.value_alterations("daily", "seriesType")})
        self.assertFalse(enum & {n for n, _ in cu.value_alterations("daily", "title")})
        chosen = dict(cu.value_alterations(0, "value", [{"value": 0}, {"value": 3}]))
        self.assertEqual((chosen["another valid name"], chosen["number of no member"]), (3, cu.NO_MEMBER))
        self.assertEqual(dict(cu.value_alterations([4], "tags"))["unknown id in a list"], [4, cu.UNKNOWN_ID])

    def test_limits_come_from_the_words_of_a_refusal(self):
        limits = lambda text: [v for _, v in cu.limits_of([{"errorMessage": text}])]
        self.assertEqual(limits("'Interval' must be between 10 and 120. You entered -1."), [10, 9, 120, 121])
        self.assertEqual(limits("'Id' must be greater than '0'."), [1, 0])
        self.assertEqual(limits("'Free' must be greater than or equal to '100'."), [100, 99])
        self.assertEqual(limits("'Age' must be less than or equal to '86400'."), [86400, 86401])
        self.assertEqual(limits("'Name' must not be empty."), [])

    def test_the_limits_are_tried_once_and_after_a_restart(self):
        body = {"id": 1, "days": 3}
        sent = []

        def once(case, said_by):
            sent.append(case.sent)
            text = "'Days' must be between 1 and 90." if type(case.sent) is int and not 1 <= case.sent <= 90 else "'Days' is wrong."
            said_by.append(cu.Answer(400, {}, [{"errorMessage": text}]))
            return None, "lost" if case.sent == 90 else ""

        runner, group = cu.Runner("sonarr", None, [], []), cu.Group("x", "item", "/x")
        cases = lambda: [c for c in cu.body_cases("PUT", "/x/1", "/x/{id}", body) if c.field == "days"]
        with self.assertRaises(cu.Lost):
            runner.every(group, cases(), body, once)
        runner.every(group, cases(), body, once)
        self.assertEqual([v for v in sent if v in (1, 90, 91) and type(v) is int], [1, 90, 91])
        self.assertEqual(group.total, len(sent))

    def test_an_alteration_always_alters(self):
        for value in (True, False, 0, 1, 1.5, "", "zz", [], {}, None, [1], {"a": 1}):
            for name, new in cu.value_alterations(value):
                self.assertFalse(cu.same(new, value), f"{name} of {value!r}")

    def test_one_field_at_a_time(self):
        body = {"id": 1, "days": 3, "quality": {"id": 4}, "items": [{"allowed": True}, {"allowed": True}]}
        for c in cu.body_cases("PUT", "/x/1", "/x/{id}", body):
            if not c.field or c.field == "id":
                continue
            sent = json.loads(c.body)
            top = c.field.split(".")[0]
            for key in body:
                if key != top:
                    self.assertEqual(sent[key], body[key], c.name)

    def test_provider_fields_go_by_name(self):
        body = {"id": 1, "fields": [{"name": "host", "value": "h"}, {"name": "port", "value": 80}]}
        found = {c.field: c for c in cu.body_cases("PUT", "/x/1", "/x/{id}", body) if c.name == "text for a number"}
        self.assertEqual(json.loads(found["fields.port"].body)["fields"], [{"name": "host", "value": "h"}, {"name": "port", "value": "zz"}])

    def test_the_name_in_other_case_carries_another_value(self):
        body = {"id": 1, "days": 3}
        sent = next(c for c in cu.body_cases("PUT", "/x/1", "/x/{id}", body) if c.name == "name in other case")
        self.assertEqual(json.loads(sent.body), {"id": 1, "Days": 4})

    def test_what_locks_the_user_out_is_never_altered(self):
        body = {"id": 1, "port": 8989, "apiKey": "k", "authenticationMethod": "forms", "proxyHostname": "127.0.0.1", "logLevel": "info"}
        cases = cu.body_cases("PUT", "/x/1", "/x/1", body)
        self.assertEqual({c.field for c in cases}, {"", "id", "logLevel"})
        self.assertNotIn("empty object", {c.name for c in cases})
        for c in cases:
            sent = json.loads(c.body) if c.field else None
            if sent:
                self.assertEqual([sent[k] for k in ("port", "apiKey", "authenticationMethod", "proxyHostname")], [8989, "k", "forms", "127.0.0.1"])

    def test_whole_bodies(self):
        bodies = {c.name: c.body for c in cu.body_cases("POST", "/x", "/x", {"label": "a"}) if not c.field}
        self.assertEqual(bodies["trailing comma"], b'{"label": "a",}')
        self.assertEqual(bodies["empty body"], b"")
        self.assertEqual(json.loads(bodies["a list for the object"]), [{"label": "a"}])

    def test_a_golden_list_names_ids_by_their_answers(self):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "artist.json").write_text('{"body": [{"id": 7}, {"id": 8}]}')
            lines = "one GET /artist/{id:artist}\ntwo GET /artist/{id:none}\nplain GET /artist\nadd POST /artist/{id:artist} x.json"
            self.assertEqual(cu.resolved(lines, Path(tmp)), ["/artist/7"])

    def test_a_difference_counts_when_it_repeats(self):
        case = cu.Case("empty", "GET", "/a", "/a", "x")
        one = cu.Difference(case, "200", "400", 2, ("an empty value", "accepted", "refused"))
        runner = cu.Runner("sonarr", None, [], [])
        answers = [(one, ""), (None, ""), (one, ""), (one, ""), (one, "")]
        runner.twice(lambda: answers.pop(0))
        self.assertEqual((runner.differences, len(answers)), ([], 3))
        runner.twice(lambda: answers.pop(0))
        self.assertEqual((len(runner.differences), len(answers)), (1, 1))
        # Known by now: not asked again.
        runner.twice(lambda: answers.pop(0))
        self.assertEqual((len(runner.differences), len(answers)), (2, 0))
        with self.assertRaises(cu.Lost):
            runner.twice(lambda: (one, "cannot be undone"))
        self.assertEqual(len(runner.differences), 3)

    def test_two_texts_of_one_failure(self):
        a, b, c = (cu.steady([{"propertyName": p, "errorMessage": t}], "2999") for p, t in
                   (("Host", "Unable to connect to qBittorrent"), ("Username", "Authentication Failure"), ("Host", "Unable to connect")))
        self.assertEqual(a, b)
        self.assertNotEqual(a, c)

    def test_a_port_moves_and_no_other_number(self):
        self.assertEqual(cu.moved(b'{"proxyPort": 5, "a": "http://h:5/5", "id": 5, "value":5, "port": 55}', 5, 6),
                         b'{"proxyPort": 6, "a": "http://h:6/5", "id": 5, "value":6, "port": 55}')

    def test_reads(self):
        cases = cu.read_cases(["/api/v3/history?page=1&pageSize=20&eventType=1", "/api/v3/series/5", "/api/v3/series/7"])
        paths = [c.path for c in cases]
        self.assertEqual(len(paths), len(set(paths)))
        self.assertIn("/api/v3/series/2147483648", paths)
        self.assertIn("/api/v3/history?pageSize=20&eventType=1&page=-1", paths)
        # A paged list is asked for an unknown order also where the golden list never names one.
        self.assertTrue(any("sortKey=nosuchkey" in p for p in paths))
        self.assertTrue(any("eventType=1&eventType=2" in p for p in paths))
        self.assertTrue(any("EVENTTYPE=1" in p for p in paths))

    def test_dates(self):
        values = {c: v for c, _, v in cu.query_alterations("start", "2026-10-01T00:00:00Z")}
        self.assertEqual(values["month first"], ["10/02/2026"])
        self.assertEqual(values["missing"], [])


class Normalisation(unittest.TestCase):
    def test_a_stack_trace_goes_and_its_message_stays(self):
        body = {"message": "Boom", "description": "System.Exception: Boom\n   at NzbDrone.Core.X()"}
        self.assertEqual(cu.steady(body, "2026-01-01T00:00:00"), {"message": "Boom"})
        # A description that is no stack trace is content.
        self.assertEqual(cu.steady({"description": "a tag"}, "2026-01-01T00:00:00"), {"description": "a tag"})

    def test_only_the_moments_of_the_run_go(self):
        since = "2020-01-01T00:00:00"
        self.assertEqual(cu.steady("2021-05-05T10:00:00Z", since), "<now>")
        self.assertEqual(cu.steady("2019-05-05T10:00:00Z", since), "2019-05-05T10:00:00Z")
        self.assertEqual(cu.steady("2999-05-05T10:00:00Z", since), "2999-05-05T10:00:00Z")

    def test_a_number_and_its_text_are_not_the_same(self):
        self.assertEqual(cu.delta({"a": 1}, {"a": "1"}), {"a": "1"})
        self.assertEqual(cu.delta({"a": 1}, {"a": True}), {"a": True})
        self.assertEqual(cu.delta({"a": 60}, {"a": 60}), {})

    def test_lists_of_named_things_go_by_name(self):
        before = {"fields": [{"name": "host", "value": "h"}, {"name": "port", "value": 1}]}
        after = {"fields": [{"name": "port", "value": 1}, {"name": "host", "value": "i"}]}
        self.assertEqual(cu.delta(before, after), {"fields[host].value": "i"})

    def test_messages_lose_the_case_they_are_about(self):
        self.assertEqual(cu.said(refused(where="days")), cu.said(refused(where="retention")))
        self.assertNotEqual(cu.said(refused("System.Int32")), cu.said(refused("System.Boolean")))


class Comparison(unittest.TestCase):
    def test_the_same_is_no_difference(self):
        self.assertIsNone(cu.difference(case(), refused(), refused(), stored=({}, {})))

    def test_what_is_stored_comes_before_the_status(self):
        d = cu.difference(case(), refused(), cu.Answer(202, JSON, {}), stored=({}, {"days": 0}))
        self.assertEqual((d.rank, d.original.split("; ")[-1], d.unarr), (0, "nothing changes", "202; becomes 0 or false"))

    def test_the_same_status_with_other_stored_values(self):
        same = cu.Answer(202, JSON, {})
        d = cu.difference(case(name="fraction", sent=60.5), same, same, stored=({"days": 60}, {"days": 60.5}))
        self.assertEqual((d.original, d.unarr), ("202; another value stored", "202; stored as sent"))

    def test_another_text_of_the_same_refusal(self):
        a, b = refused(), refused()
        b.body = {"errors": {"$.days": ["The JSON value could not be converted to System.Int32. Path: $.days | LineNumber: 1 | BytePositionInLine: 2."]}}
        self.assertEqual(cu.difference(case(), a, b).rank, 3)

    def test_what_differs_unaltered_is_not_said_again(self):
        a, b = cu.Answer(202, JSON, {"days": 1}), cu.Answer(202, {**JSON, "location": "/x/1"}, {"days": 1, "more": 2})
        usual = cu.usual_difference(a, b)
        self.assertEqual(usual, {"location", "more"})
        self.assertIsNone(cu.difference(case(), a, b, stored=({}, {}), usual=usual))
        b.body["days"] = 3
        self.assertIn("other body: the field", cu.difference(case(), a, b, stored=({}, {}), usual=usual).unarr)

    def test_the_media_type_counts(self):
        a, b = refused(), refused()
        b.headers = JSON
        self.assertEqual(cu.difference(case(), a, b).rank, 3)

    def test_other_fields_changed_are_named(self):
        self.assertEqual(cu.effect({"days": "zz", "tags[0]": 1}, "days", "zz"), "stored as sent, also changes tags")
        self.assertEqual(cu.effect({"fields[host].value": None, "fields[port].value": 0}, "fields", None), "emptied")
        self.assertEqual(cu.effect({"fields[host].value": "zz"}, "fields.host", "zz"), "stored as sent")
        self.assertEqual(cu.effect({"fields[base.limit].value": "zz"}, "fields.base.limit", "zz"), "stored as sent")


class Known(unittest.TestCase):
    ENTRY = {"app": "*", "request": "P* *", "case": "*", "original": "500*; nothing changes", "unarr": "400*; nothing changes", "reason": "wanted"}

    def found(self, status: int, stored=({}, {})):
        return cu.difference(case(), cu.Answer(500, JSON, {"message": "Value cannot be null."}), cu.Answer(status, JSON, {"message": "no"}), stored=stored)

    def test_a_wanted_refusal_is_known_and_a_save_is_not(self):
        refusal, save = self.found(400), self.found(202, ({}, {"days": 0}))
        self.assertEqual(cu.apply_known([self.ENTRY], "sonarr", [refusal, save]), [])
        self.assertEqual((refusal.known, save.known), ("wanted", ""))

    def test_an_entry_that_matches_nothing_is_reported(self):
        entries = [{**self.ENTRY, "app": "lidarr"}, {**self.ENTRY, "app": "sonarr", "field": "other"}]
        self.assertEqual(cu.apply_known(entries, "sonarr", [self.found(400)]), [entries[1]])

    def test_the_list_is_well_formed(self):
        for entry in json.loads(cu.KNOWN.read_text(encoding="utf-8")):
            self.assertLessEqual(set(entry), {"app", "request", "case", "field", "original", "unarr", "reason", "of"})
            self.assertIn(entry.get("of", "data"), ("data",))
            self.assertIn(entry["app"], ("*", *cu.APPS))
            self.assertTrue(entry["request"] and entry["reason"])


class Grouping(unittest.TestCase):
    def differences(self):
        saved = [cu.difference(case(f), refused(where=f), cu.Answer(202, JSON, {}), stored=({}, {f: 0})) for f in ("days", "retention", "age")]
        read = cu.difference(cu.Case("-1", "GET", "/api/v3/x?page=-1", "/api/v3/x", "page"), cu.Answer(400, JSON, "a"), cu.Answer(200, JSON, []))
        return [read, *saved]

    def test_one_group_a_cause_data_first(self):
        groups = cu.grouped(self.differences())
        self.assertEqual([(g["rank"], g["count"]) for g in groups], [(0, 3), (2, 1)])
        self.assertEqual((groups[0]["family"], groups[0]["original"], groups[0]["unarr"]), ("a missing or null value", "refused", "accepted"))
        (detail,) = groups[0]["details"]
        self.assertEqual((detail["unarr"], detail["cases"], detail["fields"]), ("saved, becomes 0 or false", {"null": 3}, [
            "config/ui age", "config/ui days", "config/ui retention"]))

    def test_an_add_never_starts_a_search(self):
        body = {"addOptions": {"monitor": "all", "searchForMissingEpisodes": False}, "searchForMissingEpisodes": True}
        self.assertEqual({c.field for c in cu.body_cases("POST", "/x", "/x", body) if c.field},
                         {"addOptions", "addOptions.monitor", "searchForMissingEpisodes"})

    def test_every_alteration_has_its_family(self):
        body = {"id": 1, "on": True, "n": 1, "t": "a", "l": [1], "o": {"a": 1}, "z": None}
        names = {c.name: cu.family_of(c) for c in cu.body_cases("PUT", "/x/1", "/x/{id}", body)}
        self.assertEqual({n for n, f in names.items() if f == "an unknown text"}, {"unknown text"})
        self.assertEqual([names[n] for n in ("number as text", "id: null", "empty object", "null for the object", "fraction")], [
            "a number as text", "another id in the body", "an empty value", "a body that is not the object", "a value of another type"])

    def test_a_value_of_another_type_kept_is_corruption(self):
        d = cu.difference(case(name="text for a number", sent="zz"), refused(), cu.Answer(202, JSON, {}), stored=({}, {"days": "zz"}))
        self.assertEqual(d.rank, 0)

    def test_the_type_a_refusal_names_does_not_split_a_group(self):
        ds = [cu.difference(case(f), refused(kind, f), cu.Answer(202, JSON, {}), stored=({}, {f: "zz"}))
              for f, kind in (("days", "System.Int32"), ("on", "System.Boolean"))]
        (group,) = cu.grouped(ds)
        self.assertEqual(len(group["details"]), 1)

    def test_a_creation_says_what_the_new_one_has(self):
        d = cu.difference(case(), refused(), cu.Answer(201, JSON, {}), stored=({"<created>": 0}, {"days": 0}), words=cu.creation)
        self.assertEqual((d.original.split("; ")[-1], d.unarr), ("nothing created", "201; created, becomes 0 or false"))

    def test_a_new_item_loses_its_id(self):
        item = {"id": 40, "url": "/MediaCover/40/poster.jpg", "tvdbId": 40, "alternateTitles": [{"id": 7, "movieMetadataId": 40, "title": "A"}]}
        self.assertEqual(cu.nameless(item), {"url": "/MediaCover/{id}/poster.jpg", "tvdbId": 40, "alternateTitles": [{"title": "A"}]})

    def test_the_report_has_the_request_to_repeat(self):
        result = {"app": "sonarr", "cases": 4, "requests": 9, "seconds": 1, "starts": 1, "differences": 4, "known": 0, "unused": [],
                  "problems": [], "groups": cu.grouped(self.differences())}
        text = cu.markdown(result, Path("/nowhere"), "unarr")
        self.assertIn("curl -g -X PUT", text)
        self.assertIn("'http://127.0.0.1:PORT/api/v3/x?page=-1'", text)
        self.assertLess(text.index("Data is lost or corrupted"), text.index("The status differs"))


if __name__ == "__main__":
    unittest.main()
