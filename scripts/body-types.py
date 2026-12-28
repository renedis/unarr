#!/usr/bin/env python3
"""Write what each original reads from a request body: crates/unarr-api/src/bodies/<app>.txt.

    scripts/body-types.py --app sonarr --source ../Sonarr    # a checkout of the pinned tag

Model binding refuses a value that is not of its member's type, reads names in
any case and gives a member that is left out the default of its type
(``binding.rs``). ``openapi.json`` says which class each action reads, the C#
sources what is in it: ``openapi.json`` is behind in Lidarr (the delay
profiles), and does not say which enums can be null, the numbers and the full
name of an enum, nor what a constructor or an initialiser sets.

The output, one item a line::

    enum <name> <full .NET name> <member>[=<number>] ...
    type <name> <full .NET name>[()] <member>:<type>[=<value left out>] ...
    body <method> <path> <type> [json]
    fields <settings or condition> <field>:<type> ...
    command <name> <type>       (``POST /command`` reads its body again as the class it names)

Types: ``b`` bool, ``i`` int, ``l`` long, ``u`` uint, ``d`` double, ``f`` float,
``m`` decimal, ``s`` string, ``t`` DateTime, ``p`` TimeSpan, ``o`` object, ``k`` a
pair of strings, a name of the file, ``[..]`` List, ``(..)`` array, ``<..>``
HashSet, ``{..}`` Dictionary; ``?`` can be null. The value left out is ``~`` when
the original does not write the default either. ``()``: the members are the
parameters of the class' only constructor.
With ``json`` the action answers a refusal as ``application/json`` too
(``[Produces]``), not as ``application/problem+json``. The ``fields`` are those of
the recorded schemas (``crates/unarr-api/schemas``): the members with a
``[FieldDefinition]``, those of settings within settings after a dot.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
OUT = REPO / "crates/unarr-api/src/bodies"
SCHEMAS = REPO / "crates/unarr-api/schemas"
NATIVE = REPO / "crates/unarr-core/definitions/prowlarr-native-schema.json"
CSHARP = {"bool": "b", "int": "i", "long": "l", "double": "d", "float": "f", "string": "s", "DateTime": "t",
          "TimeSpan": "p", "object": "o", "decimal": "m", "uint": "u", "dynamic": "o",
          "ExpandoObject": "{o}", "KeyValuePair<string, string>": "k"}
NUMBERS = {"b": "false", "i": "0", "l": "0", "u": "0", "m": "0", "d": "0", "f": "0"}


def camel(name: str) -> str:
    """``JsonNamingPolicy.CamelCase``."""
    out = list(name)
    for i, c in enumerate(out):
        if not c.isupper() or i > 0 and i + 1 < len(out) and not out[i + 1].isupper():
            break
        out[i] = c.lower()
    return "".join(out)


def block(text: str, start: int) -> str:
    """The text between the braces that open after `start`."""
    begin = depth = text.index("{", start)
    depth = 0
    for i in range(begin, len(text)):
        depth += {"{": 1, "}": -1}.get(text[i], 0)
        if depth == 0:
            return text[begin + 1:i]
    return text[begin + 1:]  # a brace within a text: no resource has one


class Sources:
    """The classes and enums of the original, by name."""

    def __init__(self, src: Path):
        self.classes: dict[str, list[tuple[str, str, str]]] = {}
        self.enums: dict[str, list[tuple[str, list[tuple[str, int]]]]] = {}
        for path in sorted(src.rglob("*.cs")):
            if ".Test" in str(path) or "/obj/" in str(path):
                continue
            text = path.read_text(encoding="utf-8-sig", errors="replace")
            # The comments, not the "http://" of a text.
            text = re.sub(r'("(?:[^"\\\n]|\\.)*")|//[^\n]*|/\*.*?\*/', lambda m: m[1] or "", text, flags=re.S)
            space = re.search(r"^\s*namespace ([\w.]+)", text, re.M)
            for found in re.finditer(r"\b(class|enum) (\w+)(?:<\w+>)?([^{;]*)\{", text):
                kind, name, bases = found.groups()
                body = block(text, found.start())
                full = f"{space.group(1) if space else ''}.{name}"
                if kind == "class":
                    self.classes.setdefault(name, []).append((full, bases, body))
                    continue
                members, number = [], -1
                for item in re.sub(r"\[[^\]]*\]", "", body).split(","):
                    word, _, value = (part.strip() for part in item.partition("="))
                    if word and re.fullmatch(r"-?\d+", value or "0"):  # flags and the like: no resource has one
                        number = int(value) if value else number + 1
                        members.append((camel(word), number))
                self.enums.setdefault(name, []).append((full, members))

    def find(self, name: str, members: set[str]) -> tuple | None:
        """The class of that name with the most of these members."""
        found = [(len(members & set(self.members(c))), c) for c in self.classes.get(name, ())]
        return max(found, key=lambda x: x[0])[1] if found else None

    def parents(self, bases: str):
        for base in re.findall(r"\w+", re.sub(r"<[^>]*>|\bwhere\b.*", "", bases, flags=re.S)):
            yield from self.classes.get(base, ())

    def members(self, one) -> dict[str, str]:
        """What can be set, with its C# type: the parents' members first."""
        out: dict[str, str] = {}
        for parent in self.parents(one[1]):
            out |= self.members(parent)
        for before, kind, name in re.findall(
                r"((?:\[[^\]]*\]\s*)*)public (?:virtual |override |required |new )?([\w.<>?, \[\]]+?) (\w+)\s*\{\s*get;\s*(?:set|init)", one[2]):
            if not re.search(r"\bJsonIgnore\]", before) and not kind.startswith("static "):
                out[camel(name)] = kind
        return out

    def commands(self) -> dict[str, tuple]:
        """The classes `POST /command` reads, by the name that picks them."""
        return {name.removesuffix("Command"): found[0] for name, found in sorted(self.classes.items())
                if any(parent[0].endswith(".Commands.Command") for parent in self.parents(found[0][1]))}

    def setters(self, one) -> dict[str, str]:
        """The members whose `set` has a body of its own, with their C# type."""
        out: dict[str, str] = {}
        for parent in self.parents(one[1]):
            out |= self.setters(parent)
        for found in re.finditer(r"public (?:virtual )?([\w<>?]+) (\w+)\s*\{\s*get\b(?!;)", one[2]):
            if re.search(r"\bset\b", block(one[2], found.start())):
                out[camel(found[2])] = found[1]
        return out

    def plain(self, controller: str, method: str, path: str) -> bool:
        """Whether the action has ``[Produces("application/json")]``.

        ``openapi.json`` does not tell: Radarr's lists that type for all."""
        def actions(one):
            for before, rest in re.findall(r"((?:\[[^\n]*\]\s*)+)public ([^\n]*)", one[2]):
                if "[FromBody]" in rest and (verb := re.search(r'\[(?:Http|Rest)(Post|Put|Delete)(ById)?(?:\("([^"]*)"\))?', before)):
                    end = "{id}" if verb[1] == "Put" and verb[2] else re.sub(r":\w+\}", "}", verb[3] or "")
                    yield verb[1].upper(), end, 'Produces("application/json")' in before
            for parent in self.parents(one[1]):
                yield from actions(parent)

        found = [(len(end), is_plain) for one in self.classes[f"{controller}Controller"] for verb, end, is_plain in actions(one)
                 if verb == method and path.endswith(f"/{end}" if end else "")]
        if not found:
            raise SystemExit(f"{method} {path}: not in {controller}Controller")
        return max(found, key=lambda x: x[0])[1]

    def unwritten(self, one) -> set[str]:
        """The members an answer leaves out when they have their default."""
        found = re.findall(r"JsonIgnoreCondition\.WhenWritingDefault\)\]\s*public [^;={(]*?(\w+)\s*\{", one[2])
        return {camel(n) for n in found}.union(*(self.unwritten(p) for p in self.parents(one[1])))

    def fields(self, one, prefix: str = "") -> dict[str, str]:
        """``SchemaBuilder.GetFieldMapping``: the fields, with their C# type."""
        out: dict[str, str] = {}
        for parent in self.parents(one[1]):
            out |= self.fields(parent, prefix)
        text = r'"(?:[^"\\]|\\.)*"'
        for kind, name in re.findall(
                rf"\[FieldDefinition\((?:[^\"\]]|{text})*\)\]\s*(?:\[[^\n]*\]\s*)*"
                r"public (?:virtual |override |new )*([\w.<>?, ]+?) (\w+)\s*(?:\{|=>)", one[2]):
            within = [c for c in self.classes.get(kind, ()) if "FieldDefinition(" in c[2]]
            name = name[0].lower() + name[1:]  # not `JsonNamingPolicy`: `aPIKey`
            out |= self.fields(within[0], f"{name}.") if within else {prefix + name: kind}
        return out

    def values(self, one) -> dict[str, str]:
        """What a new object has, other than the defaults of the types."""
        out: dict[str, str] = {}
        for parent in self.parents(one[1]):
            out |= self.values(parent)
        out |= {camel(n): v.strip() for n, v in re.findall(r"public [^;={(]*?(\w+)\s*\{\s*get;[^}]*\}\s*=\s*([^;]+);", one[2])}
        name = one[0].rsplit(".", 1)[1]
        assigned = r"\s*(?:this\.)?(\w+) = ([^;]+);"
        if found := re.search(rf"public {name}\(\)\s*\{{", one[2]):
            out |= {camel(n): v.strip() for n, v in re.findall(assigned, block(one[2], found.start()))}
        elif found := re.search(rf"public {name}\(\)\s*=>{assigned}", one[2]):
            out[camel(found.group(1))] = found.group(2).strip()
        elif found := re.search(rf"public {name}\(([^)]*=[^)]*)\)", one[2]):
            # The only public constructor: its parameters' own defaults.
            out |= {n: v for n, v in re.findall(r"(\w+) = (\w+)", found.group(1))}
        return out

    def built(self, one) -> bool:
        """Whether System.Text.Json gives its constructor all the members."""
        found = re.findall(rf"public {one[0].rsplit('.', 1)[1]}\(([^)]*)\)", one[2])
        parameters = set(re.findall(r"(\w+)(?: = [^,]+)?(?:,|$)", found[0])) if len(found) == 1 else set()
        return bool(parameters) and parameters >= set(self.members(one))


def value_of(text: str) -> str | None:
    if re.match(r"new (?:List|HashSet)<|new ?\(\)|\[\]", text):
        return "[]"
    if text in ("true", "false") or re.fullmatch(r"-?\d+", text):
        return text
    if found := re.fullmatch(r'"(\w*)"', text):
        return found.group(1)
    if found := re.fullmatch(r"\w+\.(\w+)", text):
        return camel(found.group(1))
    return None


class Writer:
    def __init__(self, api: dict, sources: Sources):
        self.schemas, self.sources = api["components"]["schemas"], sources
        self.lines: dict[str, str] = {}

    def of(self, kind: str) -> str:
        """The type of a C# type, and those within it."""
        null, kind = kind.endswith("?"), kind.rstrip("?")
        if kind in CSHARP:
            return CSHARP[kind] + "?" * null
        if found := re.fullmatch(r"(?:List|IList|ICollection|IEnumerable)<(.+)>", kind):
            return f"[{self.of(found.group(1))}]"
        if kind.endswith("[]"):
            return f"({self.of(kind[:-2])})"
        if found := re.fullmatch(r"HashSet<(.+)>", kind):
            return f"<{self.of(found.group(1))}>"
        if found := re.fullmatch(r"Dictionary<string, (.+)>", kind):
            return "{" + self.of(found.group(1)) + "}"
        name = kind.rsplit(".", 1)[-1]
        if name in ("HttpUri", "Version"):  # written and read as a text
            return "s"
        self.add(name)
        return name + "?" * (null and self.lines[name].startswith("enum"))

    def add(self, name: str) -> None:
        if name in self.lines:
            return
        schema = self.schemas.get(name, {})
        one = self.sources.find(name, set(schema.get("properties", ())))
        if one is None:
            found = self.sources.enums.get(name)
            if not found:
                raise SystemExit(f"{name}: not in the sources")
            full, members = next((e for e in found if sorted(m for m, _ in e[1]) == sorted(schema.get("enum", ()))), found[0])
            words = [m if n == i else f"{m}={n}" for i, (m, n) in enumerate(members)]
            self.lines[name] = f"enum {name} {full} {' '.join(words)}"
            return
        self.lines[name] = "type"  # it may be within itself
        values, unwritten, words = self.sources.values(one), self.sources.unwritten(one), []
        for member, declared in self.sources.members(one).items():
            # `ProviderResource<IndexerResource>`: a list of T is one of what it is itself.
            kind = self.of(re.sub(r"\bT\b", name, declared))
            value = value_of(values[member]) if member in values else None
            if values.get(member, "null") != "null" and value is None:
                print(f"  {name}.{member} = {values[member]}: not understood", file=sys.stderr)
            if value == "[]" and kind[0] not in "[(<":
                value = None  # `new ()` of a class: as one left out
            if member in unwritten and value is None:
                value = "~"
            words.append(f"{member}:{kind}" + (f"={value}" if value not in (None, NUMBERS.get(kind)) else ""))
        built = "()" * self.sources.built(one)
        self.lines[name] = f"type {name} {one[0]}{built} {' '.join(words)}"

    def command(self, name: str, one) -> str:
        """A command's class. Its name can be sent, though the class sets it itself."""
        kind = f"{name}Command"
        self.add(kind)
        members = {"name": "string"} | self.sources.setters(one)
        # Left out, they are not set: null.
        self.lines[kind] = " ".join([self.lines[kind], *(f"{m}:{self.of(k)}=~" for m, k in members.items())])
        return f"command {name} {kind}"

    def fields_line(self, name: str, fields: dict[str, str]) -> str:
        return " ".join(["fields", name, *(f"{n}:{self.of(k)}" for n, k in fields.items())])

    def settings(self, app: str) -> list[str]:
        """The fields of every kind of settings and condition in the recorded schemas."""
        lines: dict[str, str] = {}
        paths = sorted((SCHEMAS / app).glob("*-schema.json"))
        if app == "prowlarr":
            paths.append(NATIVE)
            # The one kind of indexer that is not in the recorded list.
            cardigann = self.sources.fields(self.sources.classes["CardigannSettings"][0])
            lines["CardigannSettings"] = self.fields_line("CardigannSettings", cardigann)
        for path in paths:
            entries = json.loads(path.read_text())
            for entry in entries if isinstance(entries, list) else ():
                name = entry.get("configContract") or entry["implementation"]
                wanted = {field["name"] for field in entry["fields"]}
                found = [self.sources.fields(c) for c in self.sources.classes.get(name, ())]
                fields = next((f for f in found if f.keys() == wanted), None)
                if fields is None:
                    raise SystemExit(f"{name}: the fields are not those of {path.name}")
                line = self.fields_line(name, fields)
                if lines.setdefault(name, line) != line:
                    raise SystemExit(f"{name}: two of that name")
        return list(lines.values())

    def body(self, schema: dict) -> str:
        if schema.get("type") == "array":
            return f"[{self.body(schema['items'])}]"
        return self.of(schema["$ref"].rsplit("/", 1)[1])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--app", required=True, choices=("sonarr", "radarr", "lidarr", "prowlarr"))
    parser.add_argument("--source", required=True, type=Path, help="a checkout of the original at the pinned tag")
    args = parser.parse_args()
    src = args.source / "src"
    version = "V3" if args.app in ("sonarr", "radarr") else "V1"
    api = json.loads((src / f"{args.app.title()}.Api.{version}/openapi.json").read_text(encoding="utf-8-sig"))
    sources = Sources(src)
    writer, bodies = Writer(api, sources), []
    for path, methods in api["paths"].items():
        path = re.sub(r"^/api/v\d", "", path)
        for method, action in methods.items():
            body = action.get("requestBody", {}).get("content", {}).get("application/json")
            if body:
                plain = " json" if sources.plain(action["tags"][0], method.upper(), path) else ""
                bodies.append(f"body {method.upper()} {path} {writer.body(body['schema'])}{plain}")
    OUT.mkdir(exist_ok=True)
    fields = writer.settings(args.app)
    commands = [writer.command(name, one) for name, one in sources.commands().items()]
    (OUT / f"{args.app}.txt").write_text("\n".join(sorted(writer.lines.values()) + sorted(bodies) + sorted(fields) + commands) + "\n")
    print(f"{args.app}: {len(bodies)} bodies, {len(writer.lines)} types, {len(fields)} settings and conditions, {len(commands)} commands")


if __name__ == "__main__":
    main()
