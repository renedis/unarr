#!/usr/bin/env python3
"""Draw the README's badges: docs/badges/<name>.svg.

    scripts/badges.py    # make badges

The versions are those of ``Cargo.toml`` and ``upstream/<app>.pin``. The badges
are files of the repository because a service that draws them on request
answers too late for GitHub at times, and the README then shows none.
``pin-bump.py`` draws them again with a new pin, a release with its version.
"""

from __future__ import annotations

import re
from pathlib import Path
from xml.sax.saxutils import escape

REPO = Path(__file__).resolve().parent.parent
OUT = REPO / "docs/badges"
COLORS = {"Sonarr": "007d9e", "Radarr": "9a6c00", "Lidarr": "00804a", "Prowlarr": "c95500"}
SVG = """<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20" role="img" aria-label="{label}: {text}">
<title>{label}: {text}</title>
<clipPath id="r"><rect width="{width}" height="20" rx="3"/></clipPath>
<g clip-path="url(#r)"><path fill="#555" d="M0 0h{left}v20H0z"/><path fill="#{color}" d="M{left} 0h{right}v20H{left}z"/></g>
<g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11">
<text x="{label_at}" y="14" textLength="{label_width}">{label}</text>
<text x="{text_at}" y="14" textLength="{text_width}">{text}</text>
</g>
</svg>
"""


def width(text: str) -> int:
    """About what Verdana takes at 11 pixels; ``textLength`` makes it exact."""
    return round(sum(4 if c in "ijl.- " else 5 if c in "rtf" else 7 for c in text))


def badge(label: str, text: str, color: str) -> str:
    label_width, text_width = width(label), width(text)
    left, right = label_width + 10, text_width + 10
    return SVG.format(label=escape(label), text=escape(text), color=color, width=left + right, left=left, right=right,
                      label_at=left / 2, label_width=label_width, text_at=left + right / 2, text_width=text_width)


def version(path: Path) -> str:
    return re.search(r'^version = "?([^"\n]+)', path.read_text(), re.M)[1].strip()


def draw(repo: Path = REPO, out: Path = OUT) -> None:
    out.mkdir(parents=True, exist_ok=True)
    badges = {"release": badge("release", "v" + version(repo / "Cargo.toml"), "6f42c1"),
              "license": badge("license", "GPL-3.0-or-later", "007ec6")}
    for app, color in COLORS.items():
        badges[app.lower()] = badge(app, version(repo / f"upstream/{app.lower()}.pin"), color)
    for name, svg in badges.items():
        (out / f"{name}.svg").write_text(svg)


if __name__ == "__main__":
    draw()
