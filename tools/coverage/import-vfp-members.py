#!/usr/bin/env python3
"""Generate class member names and topic links from VFPX Help index pages."""

import argparse
import html
import json
from pathlib import Path
import re

CLASSES = {
    "CheckBox": "_5wn12pfy6",
    "ComboBox": "_5wn12pg0a",
    "CommandButton": "_5wn12pg0y",
    "Container": "_5wn12pg25",
    "Custom": "_5wn12pg4k",
    "EditBox": "_5wn12pg6d",
    "Form": "_5wn12pg9k",
    "Grid": "_5wn12pgb8",
    "Label": "_5wn12pge2",
    "ListBox": "_5wn12pghp",
    "Page": "_5wn12pgmu",
    "PageFrame": "_5wn12pgns",
    "TextBox": "_5wn12pgxc",
    "_SCREEN": "_5wn12puby",
    "_VFP": "_5wn12pugp",
}
KINDS = {"Properties": "Property", "Methods": "Method", "Events": "Event"}


def members(source, topic):
    sections = re.split(r"<h1\b[^>]*>(.*?)</h1\s*>", source, flags=re.I | re.S)
    rows = {}
    for heading, section in zip(sections[1::2], sections[2::2]):
        kind = KINDS.get(html.unescape(re.sub(r"<[^>]+>", "", heading)).strip())
        if not kind:
            continue
        table = re.search(r"<table\b[^>]*>(.*?)</table>", section, flags=re.I | re.S)
        if not table:
            raise ValueError(f"Missing {kind} table for {topic}")
        for ref, label in re.findall(r'<a\b[^>]*href="(_5wn[0-9a-z]+)\.htm"[^>]*>(.*?)</a>',
                                     table[1], flags=re.I | re.S):
            name = html.unescape(re.sub(r"<[^>]+>", "", label)).strip().removesuffix(f" {kind}")
            if re.fullmatch(r"[A-Za-z_]\w*", name, re.ASCII):
                rows[name.upper(), kind] = (name, kind, ref.lower())
    if not rows:
        raise ValueError(f"No documented members found for {topic}")
    return sorted(rows.values(), key=lambda row: (row[0].upper(), row[1]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pages", type=Path)
    parser.add_argument("output", type=Path)
    options = parser.parse_args()
    classes = {}
    for name, topic in CLASSES.items():
        source = (options.pages / f"{topic}.htm").read_text(encoding="utf-8-sig")
        classes[name] = {"topic": topic, "members": members(source, topic)}
    lines = ['{"classes": {']
    for index, (name, value) in enumerate(classes.items()):
        comma = "," if index + 1 < len(classes) else ""
        lines.append(f"  {json.dumps(name)}: {json.dumps(value, separators=(',', ':'))}{comma}")
    lines.append("}}")
    options.output.write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
