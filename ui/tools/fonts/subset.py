#!/usr/bin/env python3
"""Cut the glyphs no page can show out of the pack's fonts, and check that nothing a page shows changed.

    python3 ui/tools/fonts/subset.py [--check] [--out DIR]

The files in ui/packs/instrument/web/fonts/ hold the characters the pack needs, and beside them every alternate of
those characters (stylistic sets, small capitals, fractions, superscripts): more than half of each file. The pages can
only reach the ones of the features a browser turns on by itself and of those the style sheets name, so the rest go.
The characters, metrics, kerning, names and hints stay.

Each file is then compared with the one before, character by character: the same width and the same outline, plain and
with each feature the style sheets use. A difference writes nothing and exits 1; a file that would not get smaller stays as it is.

Needs fontTools with brotli (pip install fonttools brotli, in a throwaway environment). Run once when a font changes;
the files are committed. Nothing of this is part of the build, the server or the pages.
"""

from __future__ import annotations

import argparse
import io
import sys
from pathlib import Path

FONTS = Path(__file__).resolve().parents[2] / "packs" / "instrument" / "web" / "fonts"
# what the style sheets turn on (ui/tools/fonts.test.js holds them to it)
KEEP = ["tnum", "cv11", "ss03"]
# what a browser turns on by itself
DEFAULT = ["calt", "ccmp", "clig", "curs", "kern", "liga", "locl", "mark", "mkmk", "rclt", "rlig"]


def cut(data: bytes) -> bytes:
    from fontTools import subset

    options = subset.Options()
    options.flavor = "woff2"
    options.layout_features = DEFAULT + KEEP
    options.layout_scripts = ["*"]
    options.name_IDs = ["*"]
    options.name_languages = ["*"]
    options.name_legacy = True
    options.notdef_outline = True
    options.hinting = True
    options.desubroutinize = True  # (only a CFF font has any: brotli packs the plain outlines better)
    font = subset.load_font(io.BytesIO(data), options)
    s = subset.Subsetter(options)
    s.populate(unicodes=list(font.getBestCmap()))
    s.subset(font)
    out = io.BytesIO()
    subset.save_font(font, out, options)
    return out.getvalue()


def singles(font, tag: str) -> dict:
    """What the feature turns one glyph into, over all its scripts (its one-to-one lookups)."""
    out: dict = {}
    gsub = font["GSUB"].table if "GSUB" in font else None
    if gsub is None or gsub.FeatureList is None:
        return out
    at = {i for r in gsub.FeatureList.FeatureRecord if r.FeatureTag == tag for i in r.Feature.LookupListIndex}
    for i in sorted(at):
        for sub in gsub.LookupList.Lookup[i].SubTable:
            sub = getattr(sub, "ExtSubTable", sub)
            if sub.LookupType == 1:
                for a, b in sub.mapping.items():
                    out.setdefault(a, b)
    return out


def shapes(data: bytes) -> dict:
    """(feature or "", character) -> (width, outline)."""
    from fontTools.pens.recordingPen import DecomposingRecordingPen
    from fontTools.ttLib import TTFont

    font = TTFont(io.BytesIO(data))
    glyphs = font.getGlyphSet()
    out = {}
    for tag in ["", *KEEP]:
        turn = singles(font, tag) if tag else {}
        for char, name in font.getBestCmap().items():
            if tag and name not in turn:
                continue
            name = turn.get(name, name)
            pen = DecomposingRecordingPen(glyphs)
            glyphs[name].draw(pen)
            out[(tag, char)] = (glyphs[name].width, pen.value)
    head, hhea, os2 = font["head"], font["hhea"], font["OS/2"]
    out["metrics"] = (head.unitsPerEm, hhea.ascent, hhea.descent, hhea.lineGap, os2.sTypoAscender, os2.sTypoDescender,
                      os2.sTypoLineGap, os2.usWinAscent, os2.usWinDescent, os2.fsSelection)
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true", help="say what would change, write nothing")
    ap.add_argument("--out", type=Path, default=FONTS, help="where to write (the pack's own folder)")
    args = ap.parse_args()
    done, bad = [], False
    for path in sorted(FONTS.glob("*.woff2")):
        old = path.read_bytes()
        new = cut(old)
        a, b = shapes(old), shapes(new)
        wrong = [k for k in a.keys() | b.keys() if a.get(k) != b.get(k)]
        print(f"{path.name}: {len(old)} -> {len(new)} bytes, {len(a) - 1} shapes compared, {len(wrong)} differ")
        if wrong:
            bad = True
            names = ["metrics" if k == "metrics" else f"{k[0] or 'plain'} U+{k[1]:04X}" for k in wrong]
            print("  differ:", ", ".join(sorted(names)[:20]))
        done.append((path.name, old, new))
    if bad or not done:
        return 1
    total = (sum(len(o) for _, o, _ in done), sum(min(len(o), len(n)) for _, o, n in done))
    print(f"all: {total[0]} -> {total[1]} bytes")
    if not args.check:
        args.out.mkdir(parents=True, exist_ok=True)
        for name, old, new in done:
            if len(new) < len(old):  # (cut before: nothing to gain)
                (args.out / name).write_bytes(new)
    return 0


if __name__ == "__main__":
    sys.exit(main())
