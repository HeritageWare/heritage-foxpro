#!/usr/bin/env python3
"""Extract the numbered entries from the VFPX numeric error index."""

import argparse
import hashlib
from html.parser import HTMLParser
from pathlib import Path
import re


class ErrorIndex(HTMLParser):
    def __init__(self):
        super().__init__()
        self.rows = []
        self.row = None
        self.cell = None

    def handle_starttag(self, tag, attrs):
        if tag == "tr":
            self.row = []
        if tag == "td" and self.row is not None:
            self.cell = ([], [])
        if tag == "a" and self.cell is not None:
            self.cell[1].append(dict(attrs).get("href", ""))

    def handle_data(self, data):
        if self.cell is not None:
            self.cell[0].append(data)

    def handle_endtag(self, tag):
        if tag == "td" and self.cell is not None:
            parts, links = self.cell
            self.row.append((" ".join("".join(parts).split()), links))
            self.cell = None
        if tag == "tr" and self.row is not None:
            self.rows.append(self.row)
            self.row = None


def extract(source):
    parser = ErrorIndex()
    parser.feed(source.decode("utf-8-sig"))
    entries = {}
    for row in parser.rows:
        if not row or not row[0][0].isascii() or not row[0][0].isdecimal():
            continue
        code = int(row[0][0])
        if len(row) != 2:
            raise ValueError(f"Unexpected row structure for error {code}")
        title, links = row[1]
        if (not 0 < code <= 65535 or code in entries or not title or len(links) != 1
                or not re.fullmatch(r"html/[a-zA-Z0-9-]+\.htm", links[0])):
            raise ValueError(f"Invalid or duplicate entry for error {code}")
        entries[code] = (title, links[0])
    if not {4, 12, 38, 1098, 1307, 2087, 2202, 2203} <= entries.keys():
        raise ValueError("Expected entries missing from the numeric index")
    return entries


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("input", type=Path)
    cli.add_argument("output", type=Path)
    args = cli.parse_args()
    source = args.input.read_bytes()
    entries = extract(source)
    header = "# VFPX numeric error index · HTML SHA-256 " + hashlib.sha256(source).hexdigest()
    rows = [f"{code}\t{title}\t{link}" for code, (title, link) in sorted(entries.items())]
    args.output.write_text("\n".join([header, *rows, ""]), encoding="utf-8")


if __name__ == "__main__":
    main()
