"""The README's badges name the versions of the tree (scripts/badges.py)."""

import importlib.util
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("badges", SCRIPTS / "badges.py")
badges = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(badges)


class Badges(unittest.TestCase):
    def test_they_are_those_of_the_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            badges.draw(out=Path(tmp))
            drawn = {p.name: p.read_text() for p in Path(tmp).iterdir()}
        self.assertEqual({p.name: p.read_text() for p in badges.OUT.iterdir()}, drawn, "run `make badges`")


if __name__ == "__main__":
    unittest.main()
