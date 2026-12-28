"""Makes `languages.txt`, `plurals.txt` and `../tests/plural_samples.txt` from the Unicode CLDR.

    python3 -I make.py FOLDER

FOLDER has the npm packages cldr-core, cldr-numbers-full, cldr-dates-full, cldr-misc-full and
cldr-localenames-full unpacked in folders of these names (each with a folder `package`), and
`plurals.xml` and `ordinals.xml` from common/supplemental of the CLDR repository at the same
release. The data is under the Unicode License v3, see `UNICODE-LICENSE.txt`.
"""

import json
import re
import sys
import xml.etree.ElementTree as ElementTree
from pathlib import Path

LANGUAGES = """ar bg bn ca cs da de de-AT de-CH el en en-AU en-CA en-GB en-IN es es-419 es-MX et eu fa fi fil fr
fr-CA fr-CH ga gl he hi hr hu hy id is it ja ka kk ko lt lv mk ms nb nl nn pl pt pt-PT ro ru sk sl
sq sr sr-Latn sv sw ta te th tr uk ur uz vi zh zh-Hant""".split()
MONEY = """AUD BRL CAD CHF CNY CZK DKK EUR GBP HUF INR JPY KRW MXN NOK PLN RUB SEK TRY UAH USD""".split()
DAYS = "sun mon tue wed thu fri sat".split()

source = Path(sys.argv[1])
here = Path(__file__).parent


def load(package, *path):
    with open(source.joinpath(package, "package", *path), encoding="utf-8") as file:
        return json.load(file)


def main(package, language, file):
    return load(package, "main", language, file)["main"][language]


def language_lines(code):
    numbers = main("cldr-numbers-full", code, "numbers.json")["numbers"]
    system = numbers["defaultNumberingSystem"]
    digits = load("cldr-core", "supplemental", "numberingSystems.json")
    digits = digits["supplemental"]["numberingSystems"][system]["_digits"]
    assert [ord(d) - ord(digits[0]) for d in digits] == list(range(10)), (code, system)
    symbols = numbers[f"symbols-numberSystem-{system}"]
    names = main("cldr-localenames-full", code, "languages.json")["localeDisplayNames"]["languages"]
    calendar = main("cldr-dates-full", code, "ca-gregorian.json")
    calendar = calendar["dates"]["calendars"]["gregorian"]
    lists = main("cldr-misc-full", code, "listPatterns.json")["listPatterns"]
    layout = main("cldr-misc-full", code, "layout.json")["layout"]["orientation"]
    own = names.get(code) or names[code.split("-")[0]]
    months, days = calendar["months"], calendar["days"]
    twelve = [str(n) for n in range(1, 13)]
    money = main("cldr-numbers-full", code, "currencies.json")["numbers"]["currencies"]
    signs = [f"{unit}={money[unit]['symbol']}" for unit in MONEY if money[unit].get("symbol", unit) != unit]
    # Georgian has large letters only for whole words.
    first = own[0] if code == "ka" else own[0].upper()
    yield "language", code, first + own[1:]
    if layout["characterOrder"] == "right-to-left":
        yield ("right-to-left",)
    yield "symbols", symbols["decimal"], symbols["group"], symbols["minusSign"], symbols["plusSign"], symbols["percentSign"], digits[0], numbers["minimumGroupingDigits"]
    standard = numbers[f"decimalFormats-numberSystem-{system}"]["standard"]
    percent = numbers[f"percentFormats-numberSystem-{system}"]["standard"]
    price = numbers[f"currencyFormats-numberSystem-{system}"]["standard"]
    yield "numbers", standard, percent, price
    yield "money", *signs
    yield "months", *(months["format"]["wide"][n] for n in twelve)
    yield "months-short", *(months["format"]["abbreviated"][n] for n in twelve)
    alone = [months["stand-alone"]["wide"][n] for n in twelve]
    if alone != [months["format"]["wide"][n] for n in twelve]:
        yield "months-alone", *alone
    yield "days", *(days["format"]["wide"][day] for day in DAYS)
    yield "days-short", *(days["format"]["abbreviated"][day] for day in DAYS)
    halves = calendar["dayPeriods"]["format"]["abbreviated"]
    yield "halves", halves["am"], halves["pm"]
    yield "dates", *(calendar["dateFormats"][size] for size in ("short", "medium", "long", "full"))
    yield "times", *(calendar["timeFormats"][size] for size in ("short", "medium"))
    for word, kind in ("and", "standard"), ("or", "or"):
        found = lists[f"listPattern-type-{kind}"]
        yield word, *(found[part] for part in ("2", "start", "middle", "end"))


def tidy(field):
    field = field if isinstance(field, str) else field["_value"]
    assert "\t" not in field and "\n" not in field and field, repr(field)
    return field


release = load("cldr-core", "package.json")["version"]
head = f"# From the Unicode CLDR {release} by make.py. Unicode License v3, see UNICODE-LICENSE.txt.\n"
with open(here / "languages.txt", "w", encoding="utf-8") as out:
    out.write(head)
    parents = {}
    table = load("cldr-core", "supplemental", "parentLocales.json")["supplemental"]["parentLocales"]
    for child, parent in table["parentLocale"].items():
        parents.setdefault(parent, []).append(child)
    for parent, children in sorted(parents.items()):
        out.write("\t".join(["parent", parent, *sorted(children)]) + "\n")
    for code in LANGUAGES:
        for line in language_lines(code):
            out.write("\t".join(map(tidy, line)) + "\n")

with (
    open(here / "plurals.txt", "w", encoding="utf-8") as rules,
    open(here / "../tests/plural_samples.txt", "w", encoding="utf-8") as samples,
):
    rules.write(head)
    samples.write(head)
    for kind, file in ("cardinal", "plurals.xml"), ("ordinal", "ordinals.xml"):
        for group in ElementTree.parse(source / file).getroot().iter("pluralRules"):
            languages = group.attrib["locales"].replace("_", "-")
            line = [kind, languages]
            for rule in group.iter("pluralRule"):
                form = rule.attrib["count"]
                condition, *given = re.split(r"@(?:integer|decimal)", rule.text or "")
                if form != "other":
                    line.append(f"{form}: {condition.strip()}")
                numbers = [n.strip() for part in given for n in part.split(",")]
                numbers = [n for n in numbers if n and n != "…" and "c" not in n and "e" not in n]
                if numbers:
                    samples.write("\t".join([kind, languages, form, " ".join(numbers)]) + "\n")
            rules.write("\t".join(line) + "\n")
