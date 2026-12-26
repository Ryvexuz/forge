# Games in several languages

Every text that a player reads has a key. The project has one file per language with the texts for these
keys. What scripts, levels, saved games and other players pass around is the key with its values, not the
finished words, so each player reads their own language and everything follows when it changes.

```text
words/en.bswords                the texts in the language they are written in first
words/de.bswords                German
words/de/sounds/guard.ogg       plays in German instead of sounds/guard.ogg
```

[key_and_door](../../game-script/examples/key_and_door) is an example in English and German. The key L
changes the language there.

## A file

```json
{
  "format": "game-words",
  "language": "de",
  "texts": {
    "door.locked": {
      "from": "The door is locked.",
      "text": "Die Tür ist verschlossen."
    },
    "menu.start": "Spiel starten"
  },
  "version": 1
}
```

The name of the file is the code of the language: `de`, `pt-BR`, `zh-Hant`. Keys are in the order of the
alphabet, one below the other, so that changes of several people seldom meet in Git.

| Entry | What it means |
|---|---|
| `source` | `true` in the one language that the texts are written in first. The others are translations |
| `name` | What a menu calls the language, if not by its own name |
| `falls_back_to` | Where texts come from that are missing here |
| `fonts` | Font files of the project whose letters go before those of other fonts |

A text is only the words, or has more to it:

| Entry | What it means |
|---|---|
| `text` | The words |
| `note` | In the source: what whoever translates should know |
| `most` | In the source: how many letters there is room for |
| `from` | In a translation: the text of the source that it was made from. When that has changed since, the translation counts as outdated |

**A text that is missing** comes from the next language in the line: that of `falls_back_to`, or else the
more general one (`de-AT`, then `de`), and at the end the source. Numbers and dates keep to the region.

## Values, plurals and choices

Texts are written in the MessageFormat of the ICU, which translators and their programs know.

| In the text | Shows |
|---|---|
| `{name}` | The value as it is; a number in the way of the language |
| `{count, plural, =0 {no keys} one {# key} other {# keys}}` | The form for the number. `#` is the number |
| `{place, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}` | The form for a rank |
| `{who, select, female {her} male {his} other {their}}` | The words for a value, such as a gender |
| `{part, number, percent}` | 50% in English, 50 % in German |
| `{price, number, ::currency/EUR .00}` | Money. Also `integer`, `::.0#`, `::sign-always`, `::group-off` |
| `{day, date, long}` | A day, as `short`, `medium`, `long` or `full` |
| `{at, time, short}` | A time of the day, `short` or `medium` |
| `{left, duration, .00}` | Seconds as 1:02.50, for clocks |
| `{names, list}` | "Ann, Bo and Cy"; `{names, list, or}` |
| `{who, particle, 은/는}` | The value with the Korean particle that fits its last letter |

- Which forms a language has comes from the CLDR: English has `one` and `other`, Polish `one`, `few`,
  `many` and `other`, Japanese only `other`. `other` is always needed.
- `offset:1` in a plural takes one off before the form is chosen, for "Ann and 3 others".
- A value can itself be a text with a key, so `{what}` can be an item in the player's language.
- An apostrophe before a brace shows the brace: `'{'`. Anywhere else it is just an apostrophe.

## Where texts are used

**Scripts**: [`text.get("key", { count = 3 })`](../../game-script/README.md#texts-in-several-languages).

**Screens, menus and cutscenes** have `{ "key": "menu.start" }` where they would have words, with
`"values": { "count": 3 }` if the text needs some. In a `.bsui` file this works for every `text` and
`hint`, in a `.bsseq` file for `text` and `who`.

**The engine** says a few things itself, such as "Loading..." and the names of keys. It knows them in
Arabic, Chinese (simplified), Dutch, English, French, German, Italian, Japanese, Korean, Polish,
Portuguese, Russian and Spanish. A game that has a text of the same key goes before that:
[engine texts](../../../domains/game/game-runtime/words/en.bswords).

## Pictures, sounds and screens of a language

A file below `words/de/` takes the place of the one with the same path in the project: a picture with
writing in it, a spoken line, or a screen that has to be laid out differently. A language without its own
file takes that of the languages it falls back to, and then the usual one.

- Only pictures, sounds and screens can differ. What decides how the game goes is the same for everybody,
  so players with different languages can play together.
- The level does not list these files, and its hash of the usual file stays.
- When the language changes, pictures on screens and new sounds follow at once. What is playing goes on.
  Screens that are open keep their layout until they are opened again, and pictures in models change with
  the next level.

## Which language a player gets

1. The one that the player chose in the game, with `text.set_language`. It is kept in `language.txt`
   beside the player's saved games.
2. The language of the computer, or the nearest one that the game has.
3. The source.

`broadsword-game --level … --language de` plays in a language without changing that choice. Rehearsals and
checks without a window use the source, so that they are the same on every computer; the instruction
`language de` changes it.

## Fonts

The built-in Inter has Latin, Greek and Cyrillic letters. Every other script needs a font that the game
brings along:

```json
"fonts": ["fonts/NotoSansJP-Regular.ttf", "fonts/NotoSansJP-Bold.ttf"]
```

Texts in this language use these fonts first, and bold texts the bold one. That matters for Chinese and
Japanese, which share characters but draw them differently. A font that a screen names itself still goes
before them. Fonts of a language are read when somebody plays in it, or when a script asks for
`text.languages()`, so that a menu can show 日本語 in its own letters.

**Arabic and Hebrew** are read from the right. Their letters join and their lines run as they should, and
screens turn around with them: rows begin at the right, `left` and `right` change places, sliders and
switches too. `mirror = false` keeps a part as it is, for example a map or the controls of a player.

**Chinese, Japanese and Korean** lines break where these languages allow it. Thai, Lao, Khmer and Burmese
are written without spaces and need a dictionary for that, which is not here: put U+200B between words,
or long lines break between letters.

## Finding mistakes

    broadsword-game --level levels/gate.bslevel --check-words

lists for each language what is missing, outdated, too long, not used anywhere, asked for without being
there, and texts whose values or plural forms do not match those of the source. It fails if something
would be shown wrong, so a build server can use it. A key that a script puts together, such as
`text.get("item." .. id)`, counts as used for all keys that begin so.

Two languages that nobody speaks help before there are translations:

| Code | What it shows |
|---|---|
| `en-XA` | `[Ļöñğéŕ ~~~]`: longer, with strange letters and in brackets. What is cut off, or has no brackets because it did not come from a file, is easy to see |
| `ar-XB` | The texts of the source from right to left, and screens turned around |

## Working with translators

    broadsword-game --level levels/gate.bslevel --export-words de.po
    broadsword-game --level levels/gate.bslevel --import-words de.po

writes and reads the files of gettext, which most programs and services for translators know. The name of
the file is the language, which may be a new one. Notes, the room for a text and the older text of what is
outdated go along. `--export-words all.csv` writes one table with all languages, for a spreadsheet.

What cannot be right is not taken in and named: a text that cannot be read, or one whose key is gone.
Texts that are plural in the way of gettext are refused too, because a text can depend on more than one
number here.

## In Studio

**View › Texts and Languages**, or a double click on any `.bswords` file, opens the
[table](../../../domains/game/words-screen/src/lib.rs) with a column for each language.

- F2 or a double click writes in a cell, and Tab goes on to the next. Texts of several lines are written
  beside the table, with the note for translators, where the game uses the text, and how it looks with
  other values.
- A mark on a cell says what is missing, outdated or wrong, and **Show** lists only those. Keys that the
  game asks for are there before they have a text.
- **Still Right** keeps a translation although the source has changed.
- **Export…** and **Import…** are for the files of translators. What comes in is one step that can be
  undone.
- **Player's Language**, in the bar with Play, is what the game shows when it is played in Studio. The
  menu editor has the same choice for the screen that is open, and its texts can have a key.
- In the cutscene editor **Text Key** and **Name Key** make a line one of these texts. The 3D view shows it
  in the player's language.

## Compared with others

By the documentation of Unreal Engine 5.9 and Unity Localization 1.5.14:

| | Here | Unreal | Unity |
|---|---|---|---|
| Texts by key | `.bswords` | String Tables | String Tables |
| Plurals, genders | ICU MessageFormat | Own forms: `{n}\|plural(one=…)` | Smart Strings: `{n:plural:…}` |
| Files per language | `words/de/…` | `L10N/de/…` | Asset Tables |
| Outdated translations | Reported, with the older text | Left out by a setting | Not mentioned |
| For translators | PO, CSV | PO | XLIFF, CSV, Google Sheets |
| Editor | A table of all languages | Localization Dashboard | Localization Tables window |
| Pseudo-localization | `en-XA`, `ar-XB` | Not mentioned | Yes, with rules to choose from |
| To other players | The key | `FText`, which keeps the key | Not mentioned |

## Limits

- XLIFF and online spreadsheets are not read.
- Names of days and months, currencies and number styles are there for the languages in
  [languages.txt](../data/languages.txt). Others get their plurals from the CLDR and
  everything else as in English.
- In the fields of Studio itself, Arabic or Hebrew mixed with Latin letters stands in the wrong order.
  The game, and the menu editor's picture, have it right.
- When a file moves in Studio, those that languages have in its place do not move along. The check lists
  them.
- Calendars other than the Gregorian one are not there.
- `string.upper` and the like do not work on a live text, see the page about scripts.

## Data

Plural rules, number and date forms come from the [CLDR 48](https://cldr.unicode.org) of the Unicode
Consortium, under the [Unicode License](../data/UNICODE-LICENSE.txt). [make.py](../data/make.py) makes
the two files from it.
