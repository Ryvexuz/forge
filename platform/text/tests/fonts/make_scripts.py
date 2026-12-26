"""Writes scripts.ttf: boxes for letters of several scripts, with rules that only work when the text
is shaped by its own script and language. Run with fontTools 4.61: python3 -I make_scripts.py"""

import pathlib

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

LETTERS = (
    "開くチャットへ次「」。、获得金币个直ー"  # Chinese and Japanese
    "열쇠가필요합니다"  # Korean
    "เปิดประตูน้ำ"  # Thai
    "কে"  # Bengali: the second is written before the first
    "Дверь"  # Cyrillic
    " abc-0123456789$!"
)
# The same letter as it is written in Japan and in Taiwan.
FORMS = {"uni76F4.JAN": 700, "uni76F4.ZHT": 800}
MARKS = "\u0e34\u0e39\u0e49"


def name(letter):
    return "space" if letter == " " else f"uni{ord(letter):04X}"


def box(width):
    pen = TTGlyphPen(None)
    pen.moveTo((50, 0))
    for corner in ((50, 700), (width - 50, 700), (width - 50, 0)):
        pen.lineTo(corner)
    pen.closePath()
    return pen.glyph()


letters = sorted(set(LETTERS))
glyphs = {".notdef": box(500), "space": TTGlyphPen(None).glyph()}
widths = {".notdef": 500, "space": 300}
for letter in letters:
    if letter != " ":
        # Letters of the far east are as wide as they are high.
        wide = 1000 if ord(letter) >= 0x3000 else 0 if letter in MARKS else 500
        glyphs[name(letter)] = box(wide or 300)
        widths[name(letter)] = wide
for form, wide in FORMS.items():
    glyphs[form] = box(wide)
    widths[form] = wide

font = FontBuilder(1000, isTTF=True)
font.setupGlyphOrder(list(glyphs))
font.setupCharacterMap({ord(c): name(c) for c in letters})
font.setupGlyf(glyphs)
font.setupHorizontalMetrics({g: (w, 50 if glyphs[g].numberOfContours else 0) for g, w in widths.items()})
font.setupHorizontalHeader(ascent=800, descent=-200)
font.setupNameTable({"familyName": "Forge Scripts", "styleName": "Regular"})
font.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
font.setupPost()
font.addOpenTypeFeatures(
    """
    languagesystem DFLT dflt;
    languagesystem hani dflt;
    languagesystem hani JAN;
    languagesystem hani ZHT;
    languagesystem bng2 dflt;
    # Rules for a script only count when the font knows the script.
    feature rlig { sub uni0061 by uni0061; } rlig;
    feature locl {
        script hani;
        language JAN; sub uni76F4 by uni76F4.JAN;
        language ZHT; sub uni76F4 by uni76F4.ZHT;
    } locl;
    """
)
font.font["head"].created = font.font["head"].modified = 0
font.font.recalcTimestamp = False
font.save(pathlib.Path(__file__).with_name("scripts.ttf"))
