# Menus and displays inside games

A screen is made in the editor as a `.bsui` file, or a script builds it out of parts, or both. A script
may show it as often as it likes, also in every frame: what is still there keeps its focus, its place in a list and its typed text, and only what
changed moves to its new look.

```lua
local function pause()
	ui.show("pause", ui.column { align = "center", justify = "center", background = "#000a",
		on_back = function() ui.close("pause") end,
		ui.column { width = 520, padding = 36, gap = 20, radius = 20, background = "#1a2029",
			enter = { opacity = 0, scale = 0.95 }, transition = 0.2,
			ui.label { "Paused", text_size = 56, weight = 700 },
			ui.slider { value = volume, on_change = function(v) volume = v end },
			ui.button { "Go on", on_press = function() ui.close("pause") end },
		},
	}, { modal = true })
end
```

## Screens from files

**Create > Menu or Display…** in the level editor makes a `.bsui` file. Its panel shows the screen as the
game draws it. Parts are chosen, moved, sized and put in another order right there; double-click a text to
write. **Try It** gives the mouse and the keys to the screen. Ready-made ones to start from are Main Menu,
Pause Menu, Settings, Display and Conversation.

```lua
ui.open("pause", {
	resume = { on_press = function() ui.close("pause") end },
	score = { "Score ", points },
	quit = false,
})
```

The first is the asset name of the file (`asset pause screen "menus/pause.bsui"`), which is also the
screen's name unless the options have another `name`. The table changes parts by their names in the file:

- a text or a number becomes what is inside,
- a table has the same entries as a part, such as `on_press`, `value` or `color`, over those of the file,
- a part, such as `ui.label "…"`, goes in its place,
- `false` leaves it out.

A name that the file does not have is an error that lists those it has. `layer` and `modal` come from the
file and can be given as with `ui.show`. `ui.part(file, parts)` gives the outermost part of a file for use
inside others, such as one line of a list, as often as needed.

The file is JSON: `"format": "game-screen"`, `"version": 1`, `layer`, `modal`, `looks` and `root`. A part
has a `kind`, a `name`, the names below for how it looks, and `children`. `look` names one of the `looks`,
which parts share; what a part has itself goes over it. Pictures and fonts are paths from the folder of
the file.

## Parts

| Part | What it is | Of its own |
|---|---|---|
| `ui.row`, `ui.column` | children side by side, or below each other | |
| `ui.stack` | children over each other, the last in front | |
| `ui.grid` | children in equal columns | `columns` (2) |
| `ui.scroll` | a column, or a row with `across`, that moves when it has no room | `across` |
| `ui.label` | text: pieces that are plain or tables such as `{ "12", color = "#fc0" }` | |
| `ui.image` | a texture of the level by its asset name | `fit` = `contain`, `cover` or `fill`; `slices` = `{ left, top, right, bottom }` pixels whose corners keep their shape; `part` = `{ x, y, width, height }` as shares |
| `ui.button` | a row to press, with a plain look | |
| `ui.toggle` | a switch | `on` |
| `ui.slider` | a number | `value`, `min` (0), `max` (1), `step` |
| `ui.field` | text the player types | `text`, `hint`, `limit` (200), `secret` |

A text or number stands for a label, `false` and `nil` for nothing, so `lost and ui.label "Lost"` works.
A part keeps its state when its place among its siblings changes only if it has a `key`.

`value`, `on` and `text` count when the control appears, and when they change after that. What the
player does in between stays.

## Screens

`ui.show(name, part, options)` opens a screen or changes the one with that name. `ui.close(name)`
takes it away, `ui.is_open(name)` asks. A screen goes away with the entity whose script showed it, with
a reload of that script (show it again in `on_reload`), and with the level.

- `layer`: higher ones are in front.
- `modal = true`: it has all input. The game gets none, and a button that is still down when the screen
  closes counts only once it has been let go.
- `on = entity`, `at = vector`: the middle of its lower edge is at this place in the level, in the space
  of the entity. Behind the camera it is hidden.

The outermost part fills the picture unless it has a size or hangs on something in the level.

Screens belong to one computer. In games for several players show them from `client_start`,
`frame_update`, `on_net_change` or a call to the player.

## Functions

`on_press`, `on_change(value)`, `on_submit(text)` (Enter in a field), `on_enter` (pointer or focus came
to it) and `on_back` (the way back, from anywhere inside). They run at the start of the next step. Where
the script decides the game they may change it, as in `on_event`. `task.wait` works.

Without `on_back` the way back is left to the game, where the same key usually ends it.

## Looks

Lengths are in units of which the picture has 1080 from top to bottom, so screens look the same at every
resolution. A picture that is higher than wide has 1080 from left to right instead.
Colours are `"#rgb"`, `"#rgba"`, `"#rrggbb"`, `"#rrggbbaa"` or numbers from 0 to 1.

| | |
|---|---|
| Size | `width`, `height`, `min_width`, `max_width`, `min_height`, `max_height`: units, `"50%"` or `"auto"`; `aspect` |
| Room | `margin`, `padding`: one number, `{ sides, top and bottom }` or `{ left, top, right, bottom }`; `gap` |
| Children | `align` = `stretch`, `start`, `center`, `end`, `baseline`; `justify` = `start`, `center`, `end`, `between`, `around`, `evenly`; `wrap` |
| Among siblings | `grow`, `shrink`, `align_self` |
| Out of the row | `left`, `top`, `right`, `bottom`: so far from the edges of the parent |
| Box | `background`: a colour or `{ from, to, degrees }`; `border`, `border_color`, `radius`, `shadow` = `{ colour, blur, x, y }`, `clip` |
| Picture | `opacity`, `offset`, `scale`, `rotate`: without a change to the room it takes |
| Text | `color`, `text_size`, `weight`, `italic`, `font`, `outline`, `outline_color`, `text_shadow`, `text_align`, `text_wrap` |
| Sides | `mirror`: `false` keeps it as it is in languages that are read from the right |
| Others | `accent`: colour of an image, and of what is on in a control; `through`: clicks go to what is behind |

What texts look like goes down to the children. `font` is the asset name of a `.ttf` or `.otf` file in
the level (`asset title font "fonts/title.ttf"`). Letters that a font does not have come from the others
and from the built-in Inter, which covers Latin, Greek and Cyrillic. Other scripts need a font. The
languages of a game can name fonts for all texts in them.

`hover`, `focused`, `pressed`, `checked` and `disabled_style` are tables of the same names that hold in
that state, the later ones over the earlier ones. `disabled = true` turns a part off. `enter` is where a
part comes from and `leave` where it goes before it disappears. `transition` is how many seconds such
changes take and `ease` how they run: `linear`, `in`, `out`, `in_out`, `back` or `bounce`.

## Several languages

Where a file has a text it can also have the key of one, with values if it needs some, and a script takes
one from `text.get`. An open screen follows when the player changes the language.
[WORDS.md](../../words/docs/WORDS.md) has the rest.

```json
{ "kind": "label", "text": { "key": "menu.coins", "values": { "count": 12 } } }
```

In a language that is read from the right, screens turn around: rows begin at the right, `left` and
`right`, the sides of `margin` and `padding`, the corners of pictures behind them, `text_align`, sliders
and switches change sides, and so do the keys that move through a text. `mirror = false` keeps a part and
what is in it as it is, `mirror = true` turns it around again. Pictures themselves are never turned.

## Input

The pointer works everywhere. Keys and gamepad go to the modal screen in front, or to a field that is
being typed in. They come from the actions `menu_up`, `menu_down`, `menu_left`, `menu_right`,
`menu_accept` and `menu_back`; Tab goes through everything in order. The focus starts at the part with
`focus = true`, or at the first one of a modal screen.

## For programs

[`Ui`](../src/ui.rs) is the whole interface without a window or a graphics card. `Ui::paint` gives boxes,
clips and an atlas of letters, which `gpu::flat` draws in one pass per picture.

## Limits

- 5,000 parts and 48 levels in one screen.
- Long lists make all their rows, also those out of view.
- Thai, Lao, Khmer and Burmese lines break between words only where the text has U+200B.
- Input methods for Chinese, Japanese and Korean type only what they have finished.
