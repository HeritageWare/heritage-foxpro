#!/usr/bin/env python3
"""Generate the documentation inventory from the VFPX HTML table of contents."""

import argparse
from hashlib import sha256
from html.parser import HTMLParser
import json
from pathlib import Path
import re

SOURCE = "https://www.vfphelp.com/vfp9/tableofcontents.htm"
BASE = "https://www.vfphelp.com/vfp9/"
TOPIC_ID = re.compile(r"(?:index|_[a-z0-9]+)\Z")
API_ROOTS = {"_5wn12puhn", "_5wn12pwf0"}
SQL_ROOTS = {"_5wn12penw", "_5wn12pweo"}


def kind(title, path):
    if API_ROOTS.intersection(path):
        return "External APIs"
    if SQL_ROOTS.intersection(path) or " - SQL Command" in title:
        return "SQL"
    if title.startswith("SYS(") or "_5wn12ptzf" in path:
        return "System APIs"
    for suffix, category in (
        (" Command", "Commands"),
        (" Function", "Functions"),
        (" Object", "Object model"),
        (" Property", "Object model"),
        (" Method", "Object model"),
        (" Event", "Object model"),
        (" Dialog Box", "IDE and dialogs"),
        (" Window", "IDE and dialogs"),
    ):
        if title.endswith(suffix):
            return category
    if title.startswith("How to:"):
        return "Workflows"
    return "Reference and guidance"


class Contents(HTMLParser):
    def __init__(self):
        super().__init__()
        self.in_nav = False
        self.stack = []
        self.anchor = None
        self.text = []
        self.topics = {}

    def handle_starttag(self, tag, attrs):
        if tag == "nav":
            self.in_nav = True
        if not self.in_nav:
            return
        if tag == "li":
            self.stack.append(None)
        if tag == "a" and self.stack:
            attrs = dict(attrs)
            key = attrs.get("id", "")
            if not TOPIC_ID.fullmatch(key) or attrs.get("href") != key + ".htm":
                raise ValueError(f"Unexpected Help topic link: {attrs}")
            self.anchor = key
            self.text = []

    def handle_data(self, data):
        if self.anchor:
            self.text.append(data)

    def handle_endtag(self, tag):
        if not self.in_nav:
            return
        if tag == "a" and self.anchor:
            key = self.anchor
            title = " ".join("".join(self.text).split())
            if not title or key in self.topics or self.stack[-1]:
                raise ValueError(f"Duplicate or invalid Help topic: {key}")
            parents = [parent for parent in self.stack[:-1] if parent]
            self.topics[key] = {
                "id": key, "title": title, "parent": parents[-1] if parents else None,
                "kind": kind(title, [*parents, key]),
            }
            self.stack[-1] = key
            self.anchor = None
        elif tag == "li":
            self.stack.pop()
        elif tag == "nav":
            if self.stack:
                raise ValueError("Unclosed topic list")
            self.in_nav = False


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("contents", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    contents = Contents()
    source = args.contents.read_bytes()
    contents.feed(source.decode("utf-8"))
    contents.close()
    topics = list(contents.topics.values())
    if len(topics) < 3000 or not topics or topics[0]["id"] != "index":
        raise ValueError("The input is missing the complete VFPX table of contents")
    rows = ",\n".join(f"    {encode(topic)}" for topic in topics)
    args.output.write_text(
        f'{{\n  "source": {encode(SOURCE)},\n  "baseUrl": {encode(BASE)},\n'
        f'  "sourceSha256": "{sha256(source).hexdigest()}",\n  "topics": [\n{rows}\n  ]\n}}\n',
        encoding="utf-8",
    )
    print(f"{len(topics)} Help topics")


if __name__ == "__main__":
    main()
