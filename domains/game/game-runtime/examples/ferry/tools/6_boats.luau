--!strict
-- The ferry with its ramp, and the rowing boat. They look along -Z, and the water is at 0.
type Part = { [string]: any }
local parts: { Part } = {}
local function add(part: Part)
	table.insert(parts, part)
end
local function box(look: string, at: { number }, size: { number }, more: Part?)
	local part: Part = { size = size, at = at, look = look, bevel = 0.012 }
	for key, value in more or {} do
		part[key] = value
	end
	add(part)
end
local function rod(look: string, at: { number }, size: { number }, more: Part?)
	box(look, at, size, more)
	parts[#parts].form = "cylinder"
	parts[#parts].sides = parts[#parts].sides or 12
end
-- A thin rod from one place to another.
local function line(look: string, from: { number }, to: { number }, thick: number)
	local dx, dy, dz = to[1] - from[1], to[2] - from[2], to[3] - from[3]
	local flat = math.sqrt(dx * dx + dz * dz)
	rod(look, { (from[1] + to[1]) / 2, (from[2] + to[2]) / 2, (from[3] + to[3]) / 2 }, { thick, math.sqrt(flat * flat + dy * dy), thick }, {
		turn = { math.deg(math.atan2(flat, dy)), math.deg(math.atan2(dx, dz)), 0 }, sides = 6, bevel = 0,
	})
end
-- A ring that faces along Z: a wheel, or a buoy that hangs on a wall. `turn` turns it around Y.
local function ring(look: string, at: { number }, wide: number, thick: number, turn: number, other: string?)
	local pieces = 18
	for i = 0, pieces - 1 do
		local around = i / pieces * 2 * math.pi
		local side = math.cos(around) * wide / 2
		local t = math.rad(turn)
		rod(if other and i % 6 < 2 then other else look, { at[1] + side * math.cos(t), at[2] + math.sin(around) * wide / 2, at[3] - side * math.sin(t) },
			{ thick, wide * math.pi / pieces * 1.16, thick }, { turn = { 0, turn, math.deg(around) }, sides = 8, bevel = 0 })
	end
end
local function make(path: string, looks: { any })
	local made = model.make({ path = path, parts = parts, looks = looks, replace = true })
	print(path, made.triangles, made.low, made.high)
	parts = {}
end
local PANE = { name = "pane", color = { 0.04, 0.055, 0.06 }, roughness = 0.05, clear = 0.74 }
local IRON = { name = "iron", color = { 0.03, 0.032, 0.035 }, roughness = 0.45, metal = 0.6 }

-- How wide the ferry is on its deck, and how deep it goes, at a place along it.
local ALONG = { -6, -5.4, -4.6, -3.4, -2, 0, 2, 3.6, 4.8, 5.6, 6.05 }
local WIDE = { 1.72, 1.86, 1.99, 2.1, 2.15, 2.15, 2.15, 2.08, 1.9, 1.62, 1.34 }
local DEEP = { 0.42, 0.16, -0.16, -0.5, -0.7, -0.75, -0.75, -0.7, -0.5, -0.22, 0.05 }
local DECK, LINE = 0.95, 0.16
local function wide_at(z: number): number
	for i = 1, #ALONG - 1 do
		if z <= ALONG[i + 1] then
			local t = math.clamp((z - ALONG[i]) / (ALONG[i + 1] - ALONG[i]), 0, 1)
			return WIDE[i] + (WIDE[i + 1] - WIDE[i]) * t
		end
	end
	return WIDE[#WIDE]
end
-- A strip along both sides, from `low` to `high` and from `inner` to `outer` next to the edge of the deck.
local function strip(look: string, low: number, high: number, inner: number, outer: number, from: number, to: number)
	for _, side in { -1, 1 } do
		local sections = {}
		local function cut(z: number)
			local w = wide_at(z)
			table.insert(sections, { at = z, outline = {
				{ side * (w + inner), low }, { side * (w + outer), low }, { side * (w + outer), high }, { side * (w + inner), high },
			} })
		end
		cut(from)
		for _, z in ALONG do
			if z > from + 0.05 and z < to - 0.05 then
				cut(z)
			end
		end
		cut(to)
		add({ form = "body", look = look, sections = sections })
	end
end

do
	-- The hull: red below the water line, green above.
	local low, high = {}, {}
	for i, z in ALONG do
		local w, deep = WIDE[i], DEEP[i]
		local middle = math.max(LINE, deep)
		local at_line = w - 0.2
		table.insert(low, { at = z, outline = {
			{ at_line, middle }, { -at_line, middle }, { -at_line + 0.1, (middle + deep) / 2 }, { -at_line + 0.5, deep }, { at_line - 0.5, deep }, { at_line - 0.1, (middle + deep) / 2 },
		} })
		table.insert(high, { at = z, outline = { { w, DECK }, { -w, DECK }, { -at_line, middle }, { at_line, middle } } })
	end
	-- Where the bow is above the water line there is nothing red.
	while DEEP[#ALONG - #low + 1] > LINE do
		table.remove(low, 1)
	end
	add({ form = "body", look = "bottom", sections = low })
	add({ form = "body", look = "hull", sections = high })
	strip("hull", DECK - 0.02, 1.34, -0.07, 0, -5.9, 6.0)
	strip("white", 1.34, 1.72, -0.07, 0, -5.9, 6.0)
	strip("varnish", 1.72, 1.79, -0.12, 0.04, -5.95, 6.05)
	strip("rubber", 0.7, 0.88, -0.03, 0.09, -5.9, 5.9)
	box("hull", { 0, 1.15, 6.02 }, { 2.7, 0.42, 0.07 })
	box("white", { 0, 1.53, 6.02 }, { 2.7, 0.38, 0.07 })
	box("varnish", { 0, 1.755, 6.02 }, { 2.78, 0.07, 0.16 })
	-- Ribs inside of the boards, and the deck.
	for i = 0, 10 do
		local z = -5.2 + i * 1.08
		for _, side in { -1, 1 } do
			box("white", { side * (wide_at(z) - 0.12), 1.33, z }, { 0.1, 0.74, 0.06 })
		end
	end
	for i = 1, 58 do
		local z = -5.95 + (i - 0.5) * 0.205
		box("planks", { 0, DECK + 0.02, z }, { 2 * wide_at(z) - 0.14, 0.05, 0.19 }, { bevel = 0.006 })
	end
	-- Tyres on ropes.
	for _, side in { -1, 1 } do
		for i = -2, 2 do
			local z = i * 2.05 + 0.3
			local w = wide_at(z) + 0.14
			rod("rubber", { side * w, 0.72, z }, { 0.66, 0.19, 0.66 }, { turn = { 0, 0, 90 }, sides = 22, bevel = 0.065 })
			rod("hull", { side * (w + 0.085), 0.72, z }, { 0.28, 0.04, 0.28 }, { turn = { 0, 0, 90 }, sides = 16, bevel = 0 })
			for _, dz in { -0.12, 0.12 } do
				line("rope", { side * (w + 0.03), 1.0, z + dz }, { side * (w - 0.09), 1.76, z + dz * 0.6 }, 0.028)
			end
		end
	end
	-- Her name on both sides of the bow, and on the stern.
	local LETTERS: { [string]: { { number } } } = {
		H = { { 0, 0, 0, 1 }, { 0.6, 0, 0.6, 1 }, { 0, 0.5, 0.6, 0.5 } },
		I = { { 0.3, 0, 0.3, 1 } },
		L = { { 0, 0, 0, 1 }, { 0, 0.04, 0.55, 0.04 } },
		D = { { 0, 0, 0, 1 }, { 0, 0.96, 0.4, 0.96 }, { 0, 0.04, 0.4, 0.04 }, { 0.6, 0.2, 0.6, 0.8 }, { 0.4, 0.98, 0.62, 0.78 }, { 0.4, 0.02, 0.62, 0.22 } },
		A = { { 0, 0, 0.32, 1 }, { 0.64, 0, 0.32, 1 }, { 0.14, 0.36, 0.5, 0.36 } },
	}
	local function name(tall: number, put: (along: number) -> ({ number }, number))
		local x = 0
		for letter in string.gmatch("HILDA", ".") do
			for _, stroke in LETTERS[letter] do
				local dx, dy = stroke[3] - stroke[1], stroke[4] - stroke[2]
				local at, turn = put((x + (stroke[1] + stroke[3]) / 2) * tall)
				box("white", { at[1], at[2] + ((stroke[2] + stroke[4]) / 2 - 0.5) * tall, at[3] }, { math.sqrt(dx * dx + dy * dy) * tall + 0.03, 0.045, 0.012 },
					{ turn = { 0, turn, math.deg(math.atan2(dy, dx)) }, bevel = 0 })
			end
			x += if letter == "I" then 0.75 else 0.95
		end
	end
	name(0.24, function(along)
		return { wide_at(-4.3) + 0.012, 1.14, -3.5 - along }, 90
	end)
	name(0.24, function(along)
		return { -wide_at(-4.3) - 0.012, 1.14, -4.55 + along }, -90
	end)
	name(0.3, function(along)
		return { -0.64 + along, 1.15, 6.062 }, 0
	end)

	-- The saloon: walls with windows and a door, benches, a table and a lamp inside.
	local W, H, FROM, TO = 1.3, 2.15, 1.35, 5.05
	local middle, long = (FROM + TO) / 2, TO - FROM
	local base = DECK + 0.04
	for _, side in { -1, 1 } do
		box("white", { side * W, base + H / 2, middle }, { long, H, 0.07 }, { turn = { 0, 90, 0 }, openings = {
			{ at = { -1.18, 1.0 }, size = { 0.82, 0.72 } }, { at = { 0, 1.0 }, size = { 0.82, 0.72 } }, { at = { 1.18, 1.0 }, size = { 0.82, 0.72 } },
		} })
		box("varnish", { side * (W + 0.03), base + 0.72, middle }, { 0.03, 0.09, long + 0.06 })
		for i = -1, 1 do
			local z = middle + i * 1.18
			box("pane", { side * W, base + 1.36, z }, { 0.012, 0.72, 0.82 }, { bevel = 0 })
			for _, up in { -1, 1 } do
				box("varnish", { side * (W + 0.03), base + 1.36 + up * 0.39, z }, { 0.05, 0.07, 0.96 })
				box("varnish", { side * (W + 0.03), base + 1.36, z + up * 0.445 }, { 0.05, 0.72, 0.07 })
			end
		end
	end
	box("white", { 0, base + H / 2, FROM }, { 2 * W + 0.07, H, 0.07 }, { openings = {
		{ at = { -0.6, 0.02 }, size = { 0.8, 1.9 } }, { at = { 0.62, 1.0 }, size = { 0.95, 0.72 } },
	} })
	box("white", { 0, base + H / 2, TO }, { 2 * W + 0.07, H, 0.07 }, { openings = { { at = { 0, 1.0 }, size = { 1.3, 0.72 } } } })
	box("pane", { 0.62, base + 1.36, FROM }, { 0.95, 0.72, 0.012 }, { bevel = 0 })
	box("pane", { 0, base + 1.36, TO }, { 1.3, 0.72, 0.012 }, { bevel = 0 })
	for _, up in { -1, 1 } do
		box("varnish", { 0.62, base + 1.36 + up * 0.39, FROM - 0.03 }, { 1.09, 0.07, 0.05 })
		box("varnish", { 0.62 + up * 0.51, base + 1.36, FROM - 0.03 }, { 0.07, 0.72, 0.05 })
		box("varnish", { 0, base + 1.36 + up * 0.39, TO + 0.03 }, { 1.44, 0.07, 0.05 })
		box("varnish", { up * 0.68, base + 1.36, TO + 0.03 }, { 0.07, 0.72, 0.05 })
		box("varnish", { -0.6 + up * 0.43, base + 0.97, FROM - 0.02 }, { 0.07, 1.94, 0.1 })
		for _, z in { FROM, TO } do
			box("varnish", { up * W, base + H / 2, z }, { 0.11, H, 0.11 })
		end
	end
	box("varnish", { -0.6, base + 1.96, FROM - 0.02 }, { 0.93, 0.08, 0.1 })
	-- The door slides beside its opening, inside.
	box("varnish", { 0.22, base + 0.96, FROM + 0.07 }, { 0.8, 1.88, 0.04 }, { openings = { { at = { 0, 1.0 }, size = { 0.5, 0.6 } } } })
	-- Inside.
	box("panel", { 0, base + 0.02, middle }, { 2 * W - 0.1, 0.03, long - 0.1 }, { bevel = 0 })
	for _, side in { -1, 1 } do
		box("varnish", { side * (W - 0.32), base + 0.43, middle + 0.25 }, { 0.48, 0.06, long - 0.9 })
		box("varnish", { side * (W - 0.1), base + 0.7, middle + 0.25 }, { 0.05, 0.42, long - 0.9 })
		for i = -1, 1 do
			box("varnish", { side * (W - 0.32), base + 0.2, middle + 0.25 + i * 1.2 }, { 0.42, 0.42, 0.05 })
		end
	end
	box("varnish", { 0, base + 0.72, middle + 0.5 }, { 0.62, 0.05, 1.3 })
	rod("iron", { 0, base + 0.36, middle + 0.5 }, { 0.09, 0.72, 0.09 })
	for _, z in { middle - 0.6, middle + 0.9 } do
		rod("light", { 0, base + H - 0.12, z }, { 0.3, 0.1, 0.3 }, { sides = 18, bevel = 0.03 })
	end
	-- The roof of the saloon, with a rail and what is kept there.
	local top = base + H
	box("white", { 0, top + 0.05, middle }, { 2 * W + 0.5, 0.1, long + 0.6 }, { bevel = 0.04 })
	box("varnish", { 0, top + 0.03, middle }, { 2 * W + 0.54, 0.05, long + 0.64 }, { bevel = 0.02 })
	for _, side in { -1, 1 } do
		line("iron", { side * 1.42, top + 0.75, 3.5 }, { side * 1.42, top + 0.75, 5.2 }, 0.035)
		line("iron", { side * 1.42, top + 0.42, 3.5 }, { side * 1.42, top + 0.42, 5.2 }, 0.025)
		for i = 0, 3 do
			line("iron", { side * 1.42, top + 0.08, 3.5 + i * 0.566 }, { side * 1.42, top + 0.76, 3.5 + i * 0.566 }, 0.035)
		end
	end
	line("iron", { -1.42, top + 0.75, 5.2 }, { 1.42, top + 0.75, 5.2 }, 0.035)
	line("iron", { -1.42, top + 0.42, 5.2 }, { 1.42, top + 0.42, 5.2 }, 0.025)
	-- The funnel, with a band.
	rod("red", { 0, top + 0.72, 4.35 }, { 0.62, 1.3, 0.62 }, { turn = { 7, 0, 0 }, sides = 22, bevel = 0.03 })
	rod("white", { 0, top + 1.05, 4.39 }, { 0.645, 0.2, 0.645 }, { turn = { 7, 0, 0 }, sides = 22, bevel = 0.01 })
	rod("iron", { 0, top + 1.4, 4.43 }, { 0.5, 0.12, 0.5 }, { turn = { 7, 0, 0 }, sides = 22, bevel = 0.02 })
	rod("iron", { 0.75, top + 0.32, 4.6 }, { 0.2, 0.45, 0.2 }, { bevel = 0.02 })
	rod("iron", { 0.75, top + 0.6, 4.52 }, { 0.3, 0.2, 0.3 }, { turn = { 60, 0, 0 }, sides = 16, bevel = 0.02 })

	-- The wheelhouse on top.
	local w, z0, z1, floor = 0.92, 1.5, 3.25, top + 0.1
	local mid = (z0 + z1) / 2
	for _, side in { -1, 1 } do
		box("white", { side * w, floor + 0.45, mid }, { 0.06, 0.9, z1 - z0 })
		box("pane", { side * w, floor + 1.26, mid }, { 0.012, 0.72, z1 - z0 - 0.1 }, { bevel = 0 })
		box("varnish", { side * w, floor + 0.9, mid }, { 0.1, 0.06, z1 - z0 + 0.06 })
		box("varnish", { side * w, floor + 1.26, mid }, { 0.07, 0.74, 0.07 })
		for _, z in { z0, z1 } do
			box("varnish", { side * w, floor + 0.86, z }, { 0.1, 1.72, 0.1 })
		end
		-- Red and green lights.
		box("iron", { side * (w + 0.12), floor + 1.0, z0 + 0.1 }, { 0.16, 0.04, 0.3 })
		rod(if side < 0 then "port" else "starboard", { side * (w + 0.12), floor + 1.1, z0 + 0.1 }, { 0.11, 0.15, 0.11 }, {})
	end
	for _, z in { z0, z1 } do
		box("white", { 0, floor + 0.45, z }, { 2 * w, 0.9, 0.06 })
		box("pane", { 0, floor + 1.26, z }, { 2 * w - 0.1, 0.72, 0.012 }, { bevel = 0 })
		box("varnish", { 0, floor + 0.9, z }, { 2 * w + 0.06, 0.06, 0.1 })
		for _, x in { -0.3, 0.3 } do
			box("varnish", { x, floor + 1.26, z }, { 0.06, 0.74, 0.07 })
		end
	end
	box("red", { 0, floor + 1.72, mid }, { 2 * w + 0.5, 0.09, z1 - z0 + 0.6 }, { bevel = 0.035 })
	box("varnish", { 0, floor + 1.65, mid }, { 2 * w + 0.3, 0.07, z1 - z0 + 0.4 })
	-- Its wheel, a desk with dials, and a stool.
	box("varnish", { 0, floor + 0.5, z0 + 0.25 }, { 1.4, 0.95, 0.34 })
	for i = -1, 1 do
		rod("dial", { i * 0.3, floor + 0.99, z0 + 0.25 }, { 0.15, 0.03, 0.15 }, { sides = 16 })
	end
	ring("varnish", { 0, floor + 0.98, z0 + 0.5 }, 0.62, 0.04, 0)
	for i = 0, 2 do
		rod("varnish", { 0, floor + 0.98, z0 + 0.5 }, { 0.03, 0.78, 0.03 }, { turn = { 0, 0, i * 60 }, sides = 6, bevel = 0 })
	end
	rod("light", { 0, floor + 1.58, mid }, { 0.2, 0.06, 0.2 }, { sides = 14 })
	-- A buoy on its side, a lamp and a horn on its roof, and the mast with ropes to bow and stern.
	ring("white", { 0, base + 0.55 + H + 0.05, z0 - 0.09 }, 0.56, 0.1, 0, "red")
	rod("iron", { 0.55, floor + 1.88, z0 + 0.1 }, { 0.26, 0.24, 0.26 }, { turn = { 90, 0, 0 }, sides = 16, bevel = 0.03 })
	rod("light", { 0.55, floor + 1.88, z0 - 0.03 }, { 0.2, 0.03, 0.2 }, { turn = { 90, 0, 0 }, sides = 16 })
	rod("iron", { 0.55, floor + 1.8, z0 + 0.1 }, { 0.05, 0.12, 0.05 }, {})
	local peak = floor + 4.0
	rod("varnish", { 0, floor + 2.85, z1 - 0.25 }, { 0.12, 2.3, 0.12 }, { narrow = 0.6 })
	line("varnish", { -0.75, floor + 3.3, z1 - 0.25 }, { 0.75, floor + 3.3, z1 - 0.25 }, 0.06)
	rod("light", { 0, peak + 0.08, z1 - 0.25 }, { 0.16, 0.2, 0.16 }, {})
	rod("iron", { 0, peak + 0.21, z1 - 0.25 }, { 0.2, 0.05, 0.2 }, {})
	for _, side in { -1, 1 } do
		line("iron", { side * 0.72, floor + 3.3, z1 - 0.25 }, { side * 1.3, top + 0.1, z1 + 0.1 }, 0.014)
	end
	-- Small lamps along the ropes to bow and stern.
	for _, to in { { 0, 1.79 + 1.2, -5.7 }, { 0, 2.6, 6.0 } } do
		local from = { 0, peak - 0.1, z1 - 0.25 }
		local last = from
		local count = if to[3] < 0 then 14 else 7
		for i = 1, count do
			local t = i / count
			local here = { 0, from[2] + (to[2] - from[2]) * t - 0.55 * math.sin(t * math.pi) * (count / 14), from[3] + (to[3] - from[3]) * t }
			line("iron", last, here, 0.014)
			if i < count then
				rod("light", { 0, here[2] - 0.07, here[3] }, { 0.075, 0.1, 0.075 }, { sides = 8 })
			end
			last = here
		end
	end
	rod("varnish", { 0, 2.3, -5.7 }, { 0.09, 1.5, 0.09 }, {})
	rod("varnish", { 0, 2.1, 6.0 }, { 0.07, 1.1, 0.07 }, { turn = { 12, 0, 0 } })
	box("flag", { 0, 2.42, 6.42 }, { 0.012, 0.34, 0.56 }, { turn = { 0, 8, 0 }, bevel = 0 })

	-- On the open deck: benches, bollards, a coil of rope, boxes and a mail bag.
	for _, side in { -1, 1 } do
		box("varnish", { side * 1.62, base + 0.42, -1.4 }, { 0.42, 0.05, 2.6 })
		for _, z in { -2.5, -1.4, -0.3 } do
			box("white", { side * 1.62, base + 0.2, z }, { 0.38, 0.4, 0.05 })
		end
		for _, z in { -4.9, 5.55 } do
			local x = side * (wide_at(z) - 0.32)
			box("iron", { x, base + 0.02, z }, { 0.2, 0.03, 0.5 })
			for _, dz in { -0.13, 0.13 } do
				rod("iron", { x, base + 0.16, z + dz }, { 0.11, 0.28, 0.11 }, { bevel = 0.02 })
			end
		end
	end
	for i = 0, 4 do
		rod("rope", { 1.35, base + 0.03 + i * 0.05, -4.1 }, { 0.62 - (i % 2) * 0.03, 0.056, 0.62 - (i % 2) * 0.03 }, { sides = 24, bevel = 0.025 })
	end
	box("planks", { -1.3, base + 0.26, 0.75 }, { 0.7, 0.5, 0.6 }, { turn = { 0, 6, 0 } })
	box("planks", { -1.25, base + 0.68, 0.78 }, { 0.5, 0.34, 0.45 }, { turn = { 0, -10, 0 } })
	add({ form = "body", look = "rope", at = { -0.62, base + 0.02, 0.86 }, sections = {
		{ at = -0.2, outline = { { -0.1, 0.1 }, { 0.1, 0.1 }, { 0.06, 0.5 }, { -0.06, 0.5 } } },
		{ at = -0.1, outline = { { -0.24, 0 }, { 0.24, 0 }, { 0.12, 0.62 }, { -0.12, 0.62 } } },
		{ at = 0.12, outline = { { -0.25, 0 }, { 0.25, 0 }, { 0.13, 0.64 }, { -0.12, 0.62 } } },
		{ at = 0.22, outline = { { -0.1, 0.1 }, { 0.1, 0.1 }, { 0.06, 0.5 }, { -0.06, 0.5 } } },
	} })
	make("models/ferry.glb", {
		PANE, IRON, { name = "rubber", color = { 0.02, 0.02, 0.021 }, roughness = 0.85 }, { name = "rope", color = { 0.4, 0.31, 0.19 }, roughness = 0.95 },
		{ name = "panel", color = { 0.3, 0.2, 0.11 }, roughness = 0.7 }, { name = "light", color = { 0.9, 0.84, 0.7 }, roughness = 0.3 },
		{ name = "dial", color = { 0.5, 0.6, 0.5 }, roughness = 0.3 }, { name = "flag", color = { 0.5, 0.05, 0.03 }, roughness = 0.9 },
		{ name = "port", color = { 0.5, 0.02, 0.01 }, roughness = 0.2 }, { name = "starboard", color = { 0.01, 0.35, 0.12 }, roughness = 0.2 },
	})
end

-- The ramp: its hinge is at 0, and it stands up while the ferry is on its way.
do
	for i = 0, 7 do
		box("planks", { 0, 0.12 + i * 0.205, 0 }, { 3.1, 0.19, 0.05 })
	end
	for _, x in { -1.4, -0.5, 0.5, 1.4 } do
		box("hull", { x, 0.84, -0.055 }, { 0.12, 1.68, 0.06 })
	end
	box("hull", { 0, 1.7, -0.02 }, { 3.2, 0.09, 0.12 })
	rod("iron", { 0, 0, 0 }, { 0.09, 3.3, 0.09 }, { turn = { 0, 0, 90 } })
	make("models/ferry_ramp.glb", { IRON })
end

-- A rowing boat: thin sides around seats, narrow at both ends.
do
	local sections = {}
	local count, half = 14, 1.9
	for i = 0, count do
		local along = i / count * 2 - 1
		local full = (1 - math.abs(along) ^ 2.6) ^ 0.75
		local w, deep = 0.03 + 0.66 * full, 0.2 + 0.3 * full
		local top = 0.52 + 0.12 * along * along
		local thin = math.min(0.028, w * 0.5)
		table.insert(sections, { at = along * half, outline = {
			{ -w, top }, { -w * 0.93, top - deep * 0.45 }, { -w * 0.6, top - deep * 0.88 }, { 0, top - deep * 1.02 }, { w * 0.6, top - deep * 0.88 }, { w * 0.93, top - deep * 0.45 }, { w, top },
			{ w - thin, top }, { w * 0.93 - thin, top - deep * 0.43 }, { w * 0.58 - thin * 0.5, top - deep * 0.82 }, { 0, top - deep * 0.94 },
			{ -w * 0.58 + thin * 0.5, top - deep * 0.82 }, { -w * 0.93 + thin, top - deep * 0.43 }, { -w + thin, top },
		} })
	end
	add({ form = "body", look = "boat", sections = sections })
	-- The rail on its edge, and a keel.
	for _, side in { -1, 1 } do
		local rail = {}
		for _, section in sections do
			local x, y = section.outline[7][1] * side, section.outline[7][2]
			table.insert(rail, { at = section.at, outline = { { x - side * 0.035, y - 0.02 }, { x + side * 0.025, y - 0.02 }, { x + side * 0.025, y + 0.03 }, { x - side * 0.035, y + 0.03 } } })
		end
		add({ form = "body", look = "beams", sections = rail })
		box("beams", { 0, 0.42, side * (half + 0.02) }, { 0.07, 0.5, 0.08 }, { turn = { side * 14, 0, 0 }, bevel = 0.02 })
	end
	box("beams", { 0, 0.02, 0 }, { 0.05, 0.08, 2.9 })
	for _, z in { -0.95, 0.05, 1.05 } do
		box("planks", { 0, 0.4, z }, { 1.26 - math.abs(z) * 0.2, 0.035, 0.26 })
	end
	for i = -3, 3 do
		if i ~= 0 then
			box("beams", { 0, 0.13 + math.abs(i) * 0.012, i * 0.42 }, { 0.7 - math.abs(i) * 0.06, 0.03, 0.05 })
		end
	end
	for _, side in { -1, 1 } do
		rod("beams", { side * 0.2, 0.47, 0.1 }, { 0.05, 2.5, 0.05 }, { turn = { 90, side * 5, 0 } })
		box("beams", { side * 0.31, 0.47, 1.45 }, { 0.15, 0.025, 0.5 }, { turn = { 0, side * 5, 0 } })
		rod("iron", { side * 0.66, 0.58, 0.45 }, { 0.03, 0.12, 0.03 }, {})
	end
	make("models/rowing_boat.glb", { IRON })
end
