#!/usr/bin/env python3
"""Verify the generated SuperCopy manual PDFs.

Checks, for each PDF:
  * it exists, starts with %PDF-, and is larger than 60 KiB;
  * it has more than one page;
  * the running footer (edition name and "page / pages") is present on pages 2..N;
  * no raw HTML tag markers leaked into the text layer.

Uses only the Python standard library. Run from anywhere:
    python verify-manual.py <a.pdf> <b.pdf>
"""

from __future__ import annotations

import re
import sys
import unicodedata
import zlib
from pathlib import Path

MIN_BYTES = 60 * 1024


def _objects(data: bytes) -> dict[int, bytes]:
    return {
        int(m.group(1)): m.group(2)
        for m in re.finditer(rb"(\d+) 0 obj(.*?)endobj", data, re.S)
    }


def _stream(objs: dict[int, bytes], number: int) -> bytes:
    body = objs.get(number, b"")
    match = re.search(rb"stream\r?\n(.*?)\r?\nendstream", body, re.S)
    if not match:
        return b""
    try:
        return zlib.decompress(match.group(1))
    except zlib.error:
        return match.group(1)


def _to_unicode(objs: dict[int, bytes], font_object: int) -> dict[int, str]:
    body = objs.get(font_object, b"")
    match = re.search(rb"/ToUnicode\s+(\d+) 0 R", body)
    if not match:
        return {}
    cmap_data = _stream(objs, int(match.group(1)))
    mapping: dict[int, str] = {}
    for section in re.findall(rb"beginbfchar(.*?)endbfchar", cmap_data, re.S):
        for src, dst in re.findall(rb"<([0-9A-Fa-f]{4})>\s*<([0-9A-Fa-f]{4})>", section):
            mapping[int(src, 16)] = chr(int(dst, 16))
    for section in re.findall(rb"beginbfrange(.*?)endbfrange", cmap_data, re.S):
        for lo, hi, base in re.findall(
            rb"<([0-9A-Fa-f]{4})>\s*<([0-9A-Fa-f]{4})>\s*<([0-9A-Fa-f]{4})>", section
        ):
            first, last, start = int(lo, 16), int(hi, 16), int(base, 16)
            for code in range(first, last + 1):
                mapping[code] = chr(start + code - first)
    return mapping


def _page_texts(data: bytes) -> list[str]:
    objs = _objects(data)
    pages: list[tuple[int, bytes]] = []
    for number, body in sorted(objs.items()):
        if b"/Type /Page\n" in body or b"/Type /Page " in body:
            pages.append((number, body))

    texts: list[str] = []
    for _, body in pages:
        fonts: dict[bytes, dict[int, str]] = {}
        for name, font_ref in re.findall(rb"/(F\d+)\s+(\d+) 0 R", body):
            fonts[name] = _to_unicode(objs, int(font_ref))

        contents = re.search(rb"/Contents\s+(\d+) 0 R", body)
        stream = _stream(objs, int(contents.group(1))) if contents else b""
        chunks: list[str] = []
        current: dict[int, str] = {}
        for token in re.finditer(
            rb"/(F\d+)\s+[\d.]+\s+Tf|\[(.*?)\]\s*TJ|<([0-9A-Fa-f]+)>\s*Tj", stream, re.S
        ):
            if token.group(1):
                current = fonts.get(token.group(1), {})
            elif token.group(2):
                for hex_string in re.findall(rb"<([0-9A-Fa-f]+)>", token.group(2)):
                    chunks.append(_decode(current, hex_string))
            else:
                chunks.append(_decode(current, token.group(3)))
        texts.append(unicodedata.normalize("NFKC", "".join(chunks)))
    return texts


def _decode(mapping: dict[int, str], hex_string: bytes) -> str:
    return "".join(
        mapping.get(int(hex_string[i : i + 4], 16), "?")
        for i in range(0, len(hex_string), 4)
    )


def verify(path: Path) -> list[str]:
    errors: list[str] = []
    if not path.is_file():
        return [f"{path.name}: missing"]
    data = path.read_bytes()
    if not data.startswith(b"%PDF-"):
        errors.append(f"{path.name}: does not start with %PDF-")
    if len(data) <= MIN_BYTES:
        errors.append(f"{path.name}: only {len(data)} bytes (expected > {MIN_BYTES})")

    page_markers = len(re.findall(rb"/Type\s*/Page[^s]", data))
    if page_markers <= 1:
        errors.append(f"{path.name}: page count {page_markers} (expected more than 1)")

    texts = _page_texts(data)
    all_text = "\n".join(texts)
    for marker in ("<div", "</div", "&amp;", "&lt;", "<!--"):
        if marker in all_text:
            errors.append(f"{path.name}: raw HTML marker leaked: {marker}")

    expected_pages = len(texts)
    if expected_pages != page_markers:
        errors.append(
            f"{path.name}: decoded {expected_pages} pages but found {page_markers} page objects"
        )

    missing_footer = []
    for index, text in enumerate(texts[1:], start=2):
        has_brand = "SuperCopy 1.0.0" in text
        has_number = f"{index} / {expected_pages}" in text
        if not (has_brand and has_number):
            missing_footer.append(index)
    if missing_footer:
        errors.append(
            f"{path.name}: footer missing/incorrect on pages {missing_footer[:8]}"
            + (" ..." if len(missing_footer) > 8 else "")
        )

    status = "OK" if not errors else "FAIL"
    print(
        f"{status:4}  {path.name:32} {len(data) / 1024:8.1f} KiB  "
        f"{page_markers:3d} pages  text-layer pages {expected_pages}"
    )
    return errors


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print(__doc__)
        return 2
    all_errors: list[str] = []
    for argument in argv[1:]:
        all_errors.extend(verify(Path(argument)))
    if all_errors:
        print("\nVerification failed:")
        for error in all_errors:
            print(f"  - {error}")
        return 1
    print("\nBoth PDFs passed verification.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
