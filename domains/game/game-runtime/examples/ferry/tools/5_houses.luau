--!strict
-- The buildings, the jetty and the lamps, out of simple shapes. The boats are in `6_boats.luau`.
type Part = { [string]: any }
local parts: { Part } = {}
local function add(part: Part)
	table.insert(parts, part)
end
local function box(look: string, at: { number }, size: { number }, more: Part?)
	local part: Part = { size = size, at = at, look = look, bevel = 0.015 }
	for key, value in more or {} do
		part[key] = value
	end
	add(part)
end
local function rod(look: string, at: { number }, size: { number }, more: Part?)
	box(look, at, size, more)
	parts[#parts].form = "cylinder"
	parts[#parts].sides = parts[#parts].sides or 10
end
local PANE = { name = "pane", color = { 0.05, 0.065, 0.07 }, roughness = 0.06, clear = 0.72 }
local FRAME = { name = "frame", color = { 0.66, 0.63, 0.55 }, roughness = 0.6 }
local DOOR = { name = "door", color = { 0.05, 0.13, 0.12 }, roughness = 0.5 }
local IRON = { name = "iron", color = { 0.03, 0.032, 0.035 }, roughness = 0.45, metal = 0.6 }
local CLOTH = { name = "cloth", color = { 0.52, 0.2, 0.13 }, roughness = 0.95 }
local WALL = { name = "wall", color = { 0.5, 0.42, 0.29 }, roughness = 0.95 }
local WOOD = { name = "wood", color = { 0.2, 0.105, 0.05 }, roughness = 0.6 }
local SHADE = { name = "shade", color = { 0.75, 0.6, 0.36 }, roughness = 0.9 }
local LAMP = { name = "lamp", color = { 0.5, 0.46, 0.38 }, roughness = 0.2 }
local WHITE = { name = "white", color = { 0.62, 0.6, 0.54 }, roughness = 0.7 }
local function make(path: string, looks: { any })
	local made = model.make({ path = path, parts = parts, looks = looks, replace = true })
	print(path, made.triangles, made.low, made.high)
	parts = {}
end

-- A window in a wall whose outside is at `z`, seen from the front. `turn` turns it to another wall.
local function window(x: number, y: number, z: number, wide: number, high: number, turn: number?, curtains: boolean?)
	local around = math.rad(turn or 0)
	local function put(look: string, dx: number, dy: number, dz: number, size: { number }, bevel: number?)
		box(look, {
			x + dx * math.cos(around) + dz * math.sin(around), y + dy, z - dx * math.sin(around) + dz * math.cos(around),
		}, size, { turn = { 0, turn or 0, 0 }, bevel = bevel or 0.006 })
	end
	put("pane", 0, 0, -0.1, { wide, high, 0.012 }, 0)
	put("frame", 0, high / 2 + 0.03, -0.04, { wide + 0.16, 0.09, 0.14 })
	put("frame", 0, -high / 2 - 0.04, 0.0, { wide + 0.24, 0.07, 0.26 })
	put("frame", -wide / 2 - 0.03, 0, -0.05, { 0.08, high, 0.12 })
	put("frame", wide / 2 + 0.03, 0, -0.05, { 0.08, high, 0.12 })
	put("frame", 0, 0, -0.08, { 0.05, high, 0.06 })
	put("frame", 0, high * 0.14, -0.08, { wide, 0.045, 0.06 })
	if curtains then
		-- In folds, drawn aside, and a short one above.
		for _, side in { -1, 1 } do
			for fold = 0, 3 do
				put("cloth", side * (wide / 2 - 0.02 - fold * 0.068), -0.02, -0.3 - (fold % 2) * 0.03, { 0.075, high + 0.1, 0.03 }, 0.01)
			end
		end
		put("cloth", 0, high / 2 - 0.05, -0.27, { wide + 0.1, 0.2, 0.03 }, 0.01)
	end
end

-- The ferry house: stone below, plaster above, a steep roof with a chimney, a porch, and a room to look into.
do
	local wide, deep, wall = 8.4, 5.8, 3.0
	local x, z = wide / 2, deep / 2
	-- Long sides with a door and windows, and gables up to the roof.
	box("plaster", { 0, wall / 2 + 0.3, z - 0.15 }, { wide, wall, 0.3 }, { openings = {
		{ at = { 1.2, 0 }, size = { 1.05, 2.15 } }, { at = { -2.2, 0.95 }, size = { 1.3, 1.25 } }, { at = { 3.1, 0.95 }, size = { 0.95, 1.25 } },
	} })
	box("plaster", { 0, wall / 2 + 0.3, -z + 0.15 }, { wide, wall, 0.3 }, { openings = {
		{ at = { -2.2, 0.95 }, size = { 1.3, 1.25 } }, { at = { 1.8, 0.95 }, size = { 1.3, 1.25 } },
	} })
	for _, side in { -1, 1 } do
		add({ form = "outline", look = "plaster", at = { side * (x - 0.15), 0.3, 0 }, turn = { 0, 90, 0 }, size = { 1, 1, 0.3 }, bevel = 0.015,
			outline = { { -z + 0.3, 0 }, { z - 0.3, 0 }, { z - 0.3, wall }, { 0, wall + 2.9 }, { -z + 0.3, wall } },
			openings = { { at = { 0, 0.95 }, size = { 1.3, 1.25 } }, { at = { 0, 3.35 }, size = { 0.8, 0.95 } } } })
		window(side * x, 0.3 + 0.95 + 0.625, 0, 1.3, 1.25, side * 90, true)
		window(side * x, 0.3 + 3.35 + 0.475, 0, 0.8, 0.95, side * 90, true)
	end
	window(-2.2, 1.875, z, 1.3, 1.25, 0, true)
	window(3.1, 1.875, z, 0.95, 1.25, 0, true)
	window(-2.2, 1.875, -z, 1.3, 1.25, 180, true)
	window(1.8, 1.875, -z, 1.3, 1.25, 180, true)
	-- The room: a floor, a ceiling with a lamp, a table and chairs, a shelf, a picture and a stove.
	box("wood", { 0, 0.36, 0 }, { wide - 0.6, 0.1, deep - 0.6 }, { bevel = 0 })
	box("wall", { 0, 3.2, 0 }, { wide - 0.6, 0.12, deep - 0.6 }, { bevel = 0 })
	box("wall", { 0.2, 1.8, -0.2 }, { 0.1, 2.8, deep - 1.6 }, { bevel = 0 })
	for i = -2, 2 do
		box("wood", { i * 1.6, 3.08, 0 }, { 0.16, 0.16, deep - 0.6 })
	end
	rod("iron", { -2.0, 2.82, 0.4 }, { 0.02, 0.5, 0.02 }, { bevel = 0 })
	rod("shade", { -2.0, 2.5, 0.4 }, { 0.46, 0.24, 0.46 }, { sides = 20, narrow = 0.45, bevel = 0 })
	box("wood", { -2.0, 1.12, 0.4 }, { 1.7, 0.06, 0.95 })
	for _, sx in { -1, 1 } do
		for _, sz in { -1, 1 } do
			box("wood", { -2.0 + sx * 0.75, 0.74, 0.4 + sz * 0.38 }, { 0.07, 0.72, 0.07 })
		end
		box("wood", { -2.0 + sx * 0.5, 0.86, -0.42 }, { 0.44, 0.05, 0.42 })
		box("wood", { -2.0 + sx * 0.5, 1.2, -0.62 }, { 0.44, 0.75, 0.04 })
	end
	rod("shade", { -1.7, 1.24, 0.5 }, { 0.12, 0.2, 0.12 }, { sides = 12 })
	for shelf = 0, 2 do
		box("wood", { 0.08, 1.3 + shelf * 0.45, -1.0 }, { 0.26, 0.035, 1.5 })
		for thing = 0, 8 do
			local tall = 0.2 + 0.1 * math.noise(thing * 3.3, shelf * 5.1)
			box(if thing % 3 == 0 then "cloth" elseif thing % 3 == 1 then "door" else "shade", { 0.06, 1.32 + shelf * 0.45 + tall / 2, -1.6 + thing * 0.15 }, { 0.16, tall, 0.07 }, { bevel = 0.004 })
		end
	end
	rod("iron", { 3.3, 0.95, -1.9 }, { 0.6, 1.1, 0.6 }, { sides = 16, bevel = 0.03 })
	rod("iron", { 3.3, 2.3, -1.9 }, { 0.16, 1.7, 0.16 }, { sides = 12 })
	-- The foot, and stones below the windows.
	box("stones", { 0, 0, 0 }, { wide + 0.24, 0.8, deep + 0.24 }, { bevel = 0.04, openings = nil })
	box("stones", { -1.85, 0.42, z + 0.06 }, { 4.9, 0.75, 0.12 }, { bevel = 0.03 })
	box("stones", { 3.05, 0.42, z + 0.06 }, { 2.5, 0.75, 0.12 }, { bevel = 0.03 })
	-- The door, with a small window.
	box("door", { 1.2, 0.3 + 1.06, z - 0.16 }, { 1.0, 2.1, 0.08 }, { openings = { { at = { 0, 1.42 }, size = { 0.4, 0.42 } } } })
	box("pane", { 1.2, 0.3 + 1.64, z - 0.16 }, { 0.4, 0.42, 0.012 }, { bevel = 0 })
	for i = -2, 2 do
		box("door", { 1.2 + i * 0.19, 0.3 + 0.7, z - 0.115 }, { 0.17, 1.3, 0.03 }, { bevel = 0.008 })
	end
	for _, side in { -1, 1 } do
		box("frame", { 1.2 + side * 0.56, 1.36, z - 0.02 }, { 0.1, 2.16, 0.14 })
	end
	box("frame", { 1.2, 2.48, z - 0.02 }, { 1.22, 0.1, 0.14 })
	box("iron", { 1.56, 1.3, z - 0.07 }, { 0.12, 0.03, 0.05 })
	box("stones", { 1.2, 0.16, z + 0.5 }, { 1.9, 0.3, 0.9 }, { bevel = 0.03 })
	box("stones", { 1.2, 0.02, z + 1.15 }, { 1.7, 0.3, 0.5 }, { bevel = 0.03 })
	-- The roof: tiles on boards on rafters, the boards at its ends, and a ridge.
	local run = z + 0.5
	local slope = math.deg(math.atan2(2.9, z))
	local long = math.sqrt(run * run + (run * 2.9 / z) ^ 2)
	local tilt = math.rad(slope)
	for _, side in { -1, 1 } do
		local function on_roof(look: string, dx: number, below: number, size: { number }, bevel: number)
			box(look, {
				dx, 0.3 + wall + 2.9 + 0.12 - math.sin(tilt) * long / 2 - below * math.cos(tilt), side * (math.cos(tilt) * long / 2 - below * math.sin(tilt)),
			}, size, { turn = { side * slope, 0, 0 }, bevel = bevel })
		end
		on_roof("roof", 0, 0, { wide + 1.0, 0.1, long }, 0.02)
		on_roof("beams", 0, 0.07, { wide + 0.94, 0.04, long - 0.05 }, 0.005)
		for i = 0, 10 do
			on_roof("beams", (i / 10 - 0.5) * (wide + 0.8), 0.16, { 0.1, 0.16, long - 0.1 }, 0.01)
		end
		for _, gable in { -1, 1 } do
			on_roof("frame", gable * (x + 0.48), 0.1, { 0.05, 0.26, long }, 0.01)
		end
		-- The gutter.
		rod("iron", { 0, 0.3 + wall - 0.52, side * (z + 0.57) }, { 0.13, wide + 1.0, 0.13 }, { turn = { 0, 0, 90 }, sides = 10 })
	end
	rod("iron", { x - 0.1, 1.5, z + 0.1 }, { 0.09, 2.6, 0.09 })
	box("roof", { 0, 0.3 + wall + 2.9 + 0.17, 0 }, { wide + 1.02, 0.12, 0.34 }, { bevel = 0.05 })
	box("stones", { -2.6, 6.4, -0.7 }, { 0.8, 2.6, 0.7 }, { bevel = 0.03 })
	box("stones", { -2.6, 7.66, -0.7 }, { 0.96, 0.16, 0.86 }, { bevel = 0.03 })
	rod("roof", { -2.6, 7.9, -0.7 }, { 0.3, 0.4, 0.3 }, { sides = 14 })
	-- What shows that somebody lives here: boxes for flowers, wood for the winter, a lamp and a horseshoe at the door.
	for _, at in { { -2.2, 1.5 }, { 3.1, 1.15 } } do
		box("wood", { at[1], 1.1, z + 0.19 }, { at[2], 0.2, 0.22 }, { bevel = 0.012 })
		box("earth", { at[1], 1.19, z + 0.19 }, { at[2] - 0.05, 0.03, 0.17 }, { bevel = 0 })
		for _, side in { -1, 1 } do
			box("iron", { at[1] + side * at[2] * 0.36, 1.0, z + 0.13 }, { 0.025, 0.14, 0.12 }, { bevel = 0.004 })
		end
	end
	for row = 0, 4 do
		for i = 0, 9 - row % 2 do
			local wide = 0.15 + 0.035 * math.noise(i * 3.1, row * 2.7, 4)
			rod("log", { -4.02 + 0.075 * (row % 2) + i * 0.158, 0.16 + row * 0.142, z + 0.36 }, { wide, 0.42 + 0.06 * math.noise(i * 1.3, row * 5.1), wide },
				{ turn = { 90, 0, 0 }, sides = 9, bevel = 0.008 })
		end
	end
	box("iron", { 0.42, 2.5, z + 0.03 }, { 0.12, 0.2, 0.03 }, { bevel = 0.006 })
	box("iron", { 0.42, 2.56, z + 0.13 }, { 0.025, 0.025, 0.22 }, { bevel = 0 })
	rod("iron", { 0.42, 2.5, z + 0.23 }, { 0.2, 0.07, 0.2 }, { sides = 12, narrow = 0.3 })
	rod("lamp", { 0.42, 2.385, z + 0.23 }, { 0.12, 0.17, 0.12 }, { sides = 12, narrow = 1.15 })
	rod("iron", { 0.42, 2.285, z + 0.23 }, { 0.14, 0.03, 0.14 }, { sides = 12 })
	for i = -3, 3 do
		local around = math.rad(90 + i * 38)
		box("iron", { 1.2 + math.cos(around) * 0.09, 2.64 - math.sin(around) * 0.1, z + 0.03 }, { 0.055, 0.03, 0.02 }, { turn = { 0, 0, 90 - math.deg(around) }, bevel = 0.004 })
	end
	-- The porch over the door: tiles on closed boards, with a board along each edge.
	for _, side in { -1, 1 } do
		box("posts", { 1.2 + side * 1.1, 1.3, z + 1.35 }, { 0.13, 2.5, 0.13 })
		box("beams", { 1.2 + side * 1.1, 2.62, z + 0.7 }, { 0.12, 0.14, 1.5 })
		box("beams", { 1.2 + side * 0.86, 2.36, z + 1.35 }, { 0.6, 0.08, 0.08 }, { turn = { 0, 0, side * -45 } })
		box("stones", { 1.2 + side * 1.1, 0.05, z + 1.35 }, { 0.3, 0.3, 0.3 }, { bevel = 0.03 })
	end
	box("beams", { 1.2, 2.6, z + 1.35 }, { 2.5, 0.16, 0.14 })
	box("roof", { 1.2, 3.03, z + 0.82 }, { 2.86, 0.09, 1.96 }, { turn = { 17, 0, 0 } })
	box("beams", { 1.2, 2.965, z + 0.82 }, { 2.76, 0.045, 1.9 }, { turn = { 17, 0, 0 }, bevel = 0 })
	for i = -3, 3 do
		box("beams", { 1.2 + i * 0.42, 2.9, z + 0.82 }, { 0.08, 0.1, 1.84 }, { turn = { 17, 0, 0 } })
	end
	for _, side in { -1, 1 } do
		box("frame", { 1.2 + side * 1.42, 2.96, z + 0.82 }, { 0.04, 0.2, 1.98 }, { turn = { 17, 0, 0 }, bevel = 0.008 })
	end
	box("frame", { 1.2, 2.69, z + 1.755 }, { 2.88, 0.17, 0.04 }, { bevel = 0.008 })
	make("models/ferry_house.glb", {
		PANE, FRAME, DOOR, IRON, CLOTH, WALL, WOOD, SHADE, LAMP, { name = "earth", color = { 0.06, 0.042, 0.028 }, roughness = 1 },
		{ name = "log", color = { 0.4, 0.28, 0.16 }, roughness = 0.9 },
	})
end

-- The boat shed: standing boards on a frame, open to the water.
do
	local wide, deep, wall = 6.4, 8.2, 3.1
	local x, z = wide / 2, deep / 2
	for _, side in { -1, 1 } do
		add({ form = "outline", look = "planks", at = { side * x, 0.1, 0 }, turn = { 0, side * 90, 0 }, size = { 1, 1, 0.08 }, bevel = 0.01,
			outline = { { -z, 0 }, { z, 0 }, { z, wall }, { -z, wall } },
			openings = { { at = { -2.2, 1.15 }, size = { 1.1, 0.85 } }, { at = { 2.4, 1.15 }, size = { 1.1, 0.85 } } } })
		for _, along in { -2.2, 2.4 } do
			window(side * (x + 0.04), 0.1 + 1.15 + 0.425, -side * along, 1.1, 0.85, side * 90)
		end
		-- Narrow boards over the gaps between the wide ones, and one along the foot.
		for i = 0, 26 do
			local along = -z + 0.15 + i * (deep - 0.3) / 26
			local over = false
			for _, at in { -2.2, 2.4 } do
				over = over or math.abs(-side * along - at) < 0.7
			end
			if over then
				box("planks", { side * (x + 0.055), 0.1 + 0.52, along }, { 0.035, 1.04, 0.05 }, { bevel = 0.006 })
				box("planks", { side * (x + 0.055), 0.1 + 2.62, along }, { 0.035, 0.96, 0.05 }, { bevel = 0.006 })
			else
				box("planks", { side * (x + 0.055), wall / 2 + 0.1, along }, { 0.035, wall, 0.05 }, { bevel = 0.006 })
			end
		end
		box("beams", { side * (x + 0.06), 0.2, 0 }, { 0.06, 0.22, deep }, { bevel = 0.008 })
		for i = -2, 2 do
			box("posts", { side * (x - 0.12), wall / 2 + 0.1, i * (z - 0.1) / 2 }, { 0.16, wall, 0.16 })
		end
		box("beams", { side * (x - 0.12), wall + 0.1, 0 }, { 0.2, 0.2, deep + 0.3 })
		-- White boards on the corners.
		for _, back in { -1, 1 } do
			box("frame", { side * (x + 0.02), wall / 2 + 0.1, back * (z + 0.02) }, { 0.16, wall, 0.16 }, { bevel = 0.01 })
		end
	end
	add({ form = "outline", look = "planks", at = { 0, 0.1, z }, size = { 1, 1, 0.08 }, outline = { { -x, 0 }, { x, 0 }, { x, wall }, { 0, wall + 1.9 }, { -x, wall } },
		openings = { { at = { -1.4, 0 }, size = { 1.2, 2.15 } }, { at = { 1.2, 1.1 }, size = { 1.2, 0.9 } } } })
	add({ form = "outline", look = "planks", at = { 0, 0.1, -z }, size = { 1, 1, 0.08 }, outline = { { -x, wall }, { x, wall }, { 0, wall + 1.9 } } })
	window(1.2, 0.1 + 1.1 + 0.45, z + 0.04, 1.2, 0.9)
	-- A frame around the door, which stands open.
	for _, side in { -1, 1 } do
		box("frame", { -1.4 + side * 0.65, 1.2, z + 0.03 }, { 0.12, 2.2, 0.16 }, { bevel = 0.01 })
	end
	box("frame", { -1.4, 2.32, z + 0.03 }, { 1.42, 0.13, 0.16 }, { bevel = 0.01 })
	local open = math.rad(112)
	local function on_door(look: string, along: number, y: number, out: number, size: { number })
		box(look, {
			-2.0 + along * math.cos(open) + out * math.sin(open), y, z + 0.1 + along * math.sin(open) - out * math.cos(open),
		}, size, { turn = { 0, -112, 0 }, bevel = 0.008 })
	end
	on_door("planks", 0.58, 1.2, 0, { 1.14, 2.1, 0.05 })
	for _, y in { 0.5, 1.9 } do
		on_door("beams", 0.58, y, 0.05, { 1.06, 0.14, 0.04 })
		on_door("beams", 0.58, y, -0.05, { 1.06, 0.14, 0.04 })
	end
	for i = -2, 2 do
		box("beams", { 0, wall + 0.2, i * (z - 0.1) / 2 }, { wide, 0.18, 0.16 })
	end
	local slope = math.deg(math.atan2(1.9, x))
	local long = math.sqrt((x + 0.5) ^ 2 + ((x + 0.5) * 1.9 / x) ^ 2)
	for _, side in { -1, 1 } do
		local tilt = math.rad(slope)
		local mid = { side * math.cos(tilt) * long / 2, 0.1 + wall + 1.9 + 0.12 - math.sin(tilt) * long / 2, 0 }
		box("sheet", mid, { long, 0.05, deep + 0.9 }, { turn = { 0, 0, -side * slope } })
		for i = -4, 4 do
			box("beams", { mid[1], mid[2] - 0.09, i * (z + 0.3) / 4 }, { long - 0.1, 0.12, 0.08 }, { turn = { 0, 0, -side * slope } })
		end
		for _, back in { -1, 1 } do
			box("frame", { mid[1], mid[2] - 0.06, back * (z + 0.45) }, { long, 0.2, 0.05 }, { turn = { 0, 0, -side * slope }, bevel = 0.01 })
		end
	end
	box("sheet", { 0, wall + 2.14, 0 }, { 0.3, 0.05, deep + 0.92 })
	box("stones", { 0, -0.1, 0 }, { wide + 0.3, 0.56, deep + 0.3 }, { bevel = 0.04 })
	-- On the wall towards the road: a big door on a rail, oars, a net on pegs and a life ring.
	rod("iron", { x + 0.13, 2.56, -0.2 }, { 0.05, 3.0, 0.05 }, { turn = { 90, 0, 0 }, sides = 8 })
	box("planks", { x + 0.13, 1.36, 0.45 }, { 0.05, 2.3, 1.5 }, { bevel = 0.01 })
	for _, y in { 0.45, 2.25 } do
		box("white", { x + 0.17, y, 0.45 }, { 0.03, 0.13, 1.5 }, { bevel = 0.006 })
	end
	box("white", { x + 0.17, 1.35, 0.45 }, { 0.03, 0.13, 2.28 }, { turn = { 50, 0, 0 }, bevel = 0.006 })
	for _, along in { -0.1, 1.0 } do
		box("iron", { x + 0.16, 2.5, along }, { 0.03, 0.22, 0.05 }, { bevel = 0.004 })
	end
	box("iron", { x + 0.18, 1.3, -0.16 }, { 0.03, 0.22, 0.03 }, { bevel = 0.006 })
	for i = 0, 11 do
		local around = math.rad(i * 30)
		box(if i % 3 == 0 then "cloth" else "white", { x + 0.13, 1.72 + math.sin(around) * 0.27, 3.5 + math.cos(around) * 0.27 }, { 0.09, 0.15, 0.1 },
			{ turn = { -i * 30, 0, 0 }, bevel = 0.02 })
	end
	for i = 0, 1 do
		rod("wood", { x + 0.16 + i * 0.05, 1.62, -1.0 - i * 0.22 }, { 0.05, 2.7, 0.05 }, { turn = { 3 - i * 5, 0, 0 }, sides = 8 })
		box("wood", { x + 0.16 + i * 0.05, 0.62, -0.95 - i * 0.12 }, { 0.03, 0.75, 0.16 }, { turn = { 3 - i * 5, 0, 0 } })
	end
	-- Oars and a net on the wall inside.
	for i = 0, 1 do
		rod("wood", { x - 0.3, 1.5, 1.4 + i * 0.35 }, { 0.05, 2.5, 0.05 }, { turn = { 0, 0, 5 } })
		box("wood", { x - 0.2, 2.85, 1.4 + i * 0.35 }, { 0.03, 0.6, 0.17 }, { turn = { 0, 0, 5 } })
	end
	make("models/boat_shed.glb", { PANE, FRAME, WOOD, IRON, WHITE, CLOTH })
end

-- A piece of the jetty, four metres long, and its head.
local function jetty(wide: number, long: number, posts: { { number } })
	local count = math.floor(long / 0.2)
	for i = 1, count do
		local lean = math.noise(i * 1.7, wide, 3)
		box("planks", { lean * 0.03, 0.02 + lean * 0.01, -long / 2 + (i - 0.5) * 0.2 }, { wide + math.noise(i * 2.3, 5) * 0.1, 0.05, 0.175 }, { turn = { 0, lean * 1.2, 0 }, bevel = 0.008 })
	end
	for _, side in { -1, 1 } do
		box("beams", { side * (wide / 2 - 0.25), -0.12, 0 }, { 0.14, 0.2, long })
	end
	for _, at in posts do
		rod("posts", { at[1], -1.6 + at[3] / 2, at[2] }, { 0.24, 4.2 + at[3], 0.24 }, { sides = 14, bevel = 0.03 })
		if at[1] > 0 then
			box("beams", { 0, -0.3, at[2] }, { wide, 0.16, 0.12 })
		end
	end
end
-- A rope around something: rings on top of each other.
local function rope(x: number, y: number, z: number, wide: number, rings: number)
	for ring = 0, rings - 1 do
		rod("rope", { x, y + ring * 0.05, z }, { wide, 0.058, wide }, { sides = 20, bevel = 0.024 })
	end
end
local ROPE = { name = "rope", color = { 0.36, 0.28, 0.17 }, roughness = 0.95 }
local RUBBER = { name = "rubber", color = { 0.02, 0.02, 0.021 }, roughness = 0.85 }
jetty(2.4, 4, { { -1.15, -1.8, 0 }, { 1.15, -1.8, 0 } })
make("models/jetty.glb", {})
do
	-- The head: bollards with ropes, old tyres where boats lie, and a ladder into the water.
	jetty(6.4, 5, { { -3.0, -2.2, 0.6 }, { 3.0, -2.2, 0.6 }, { -3.0, 2.2, 0.2 }, { 3.0, 2.2, 0.2 }, { 0, -2.2, -0.2 } })
	rope(-3.0, 0.5, -2.2, 0.3, 4)
	rope(3.0, 0.42, -2.2, 0.3, 5)
	for _, x in { -1.5, 1.5 } do
		rod("rubber", { x, -0.35, -2.58 }, { 0.62, 0.17, 0.62 }, { turn = { 90, 0, 0 }, sides = 20, bevel = 0.06 })
		rod("beams", { x, -0.35, -2.66 }, { 0.26, 0.04, 0.26 }, { turn = { 90, 0, 0 }, sides = 16, bevel = 0 })
		rod("rope", { x, -0.02, -2.6 }, { 0.03, 0.4, 0.03 }, { sides = 6, bevel = 0 })
	end
	for _, x in { -2.2, 2.2 } do
		rod("iron", { x, 0.17, -2.1 }, { 0.17, 0.3, 0.17 }, { sides = 14, bevel = 0.02 })
		rod("iron", { x, 0.33, -2.1 }, { 0.27, 0.07, 0.27 }, { sides = 14, bevel = 0.025 })
		box("iron", { x, 0.05, -2.1 }, { 0.36, 0.03, 0.36 }, { bevel = 0.005 })
	end
	for _, x in { -0.25, 0.25 } do
		box("posts", { -3.28, -0.4, 0.6 + x }, { 0.07, 2.6, 0.06 })
	end
	for i = 0, 6 do
		box("beams", { -3.28, 0.6 - i * 0.32, 0.6 }, { 0.05, 0.06, 0.5 }, { bevel = 0.008 })
	end
	make("models/jetty_head.glb", { ROPE, RUBBER, IRON })
end

-- A lamp on a post: the keeper lights it by hand. One stands on a stone, the other is bolted to planks.
local function lamp(foot: string)
	if foot == "stone" then
		rod("stones", { 0, 0.05, 0 }, { 0.62, 0.5, 0.62 }, { narrow = 0.86, bevel = 0.03 })
	else
		box("iron", { 0, 0.03, 0 }, { 0.46, 0.03, 0.46 }, { bevel = 0.006 })
		for _, dx in { -1, 1 } do
			for _, dz in { -1, 1 } do
				rod("iron", { dx * 0.17, 0.06, dz * 0.17 }, { 0.05, 0.04, 0.05 }, { sides = 6, bevel = 0.006 })
			end
			box("iron", { dx * 0.095, 0.24, 0 }, { 0.02, 0.4, 0.17 }, { bevel = 0.005 })
			box("beams", { dx * 0.24, 0.24, 0 }, { 0.46, 0.08, 0.08 }, { turn = { 0, 0, -dx * 52 } })
		end
	end
	box("posts", { 0, 1.36, 0 }, { 0.15, 2.6, 0.15 }, { narrow = 0.9, bevel = 0.025 })
	box("beams", { 0.3, 2.5, 0 }, { 0.92, 0.1, 0.1 })
	box("beams", { 0.24, 2.22, 0 }, { 0.62, 0.07, 0.07 }, { turn = { 0, 0, 45 } })
	-- White paint with a red ring, so that one finds a dark lamp from far away.
	for _, ring in { { "white", 1.72, 0.44 }, { "red", 1.72, 0.12 } } do
		local wide = if ring[1] == "red" then 0.158 else 0.153
		box(ring[1] :: string, { 0, ring[2] :: number, 0 }, { wide, ring[3] :: number, wide }, { bevel = 0.022 })
	end
	-- The hook, a hood, the glass in its cage, and a plate below.
	box("iron", { 0.6, 2.4, 0 }, { 0.02, 0.14, 0.02 }, { bevel = 0 })
	rod("iron", { 0.6, 2.31, 0 }, { 0.09, 0.06, 0.09 }, { sides = 12 })
	rod("iron", { 0.6, 2.245, 0 }, { 0.34, 0.1, 0.34 }, { sides = 12, narrow = 0.3 })
	rod("lamp", { 0.6, 2.05, 0 }, { 0.19, 0.29, 0.19 }, { sides = 12, narrow = 1.15 })
	rod("iron", { 0.6, 1.885, 0 }, { 0.22, 0.05, 0.22 }, { sides = 12 })
	for i = 0, 5 do
		local around = math.rad(i * 60)
		box("iron", { 0.6 + math.cos(around) * 0.118, 2.05, math.sin(around) * 0.118 }, { 0.014, 0.3, 0.014 }, { bevel = 0 })
	end
	make(if foot == "stone" then "models/lamp_post.glb" else "models/lamp_jetty.glb", { IRON, LAMP, WHITE, { name = "red", color = { 0.42, 0.05, 0.03 }, roughness = 0.7 } })
end
lamp("stone")
lamp("iron")

-- A bench, a fence of three metres, and a board with a roof, with the times and the way of the ferry.
do
	for i = 0, 2 do
		box("planks", { 0, 0.46, -0.16 + i * 0.16 }, { 1.8, 0.045, 0.145 }, { bevel = 0.01 })
	end
	for i = 0, 1 do
		box("planks", { 0, 0.68 + i * 0.17, 0.27 + i * 0.03 }, { 1.8, 0.14, 0.04 }, { turn = { 10, 0, 0 }, bevel = 0.01 })
	end
	for _, side in { -1, 1 } do
		box("posts", { side * 0.7, 0.22, -0.12 }, { 0.09, 0.44, 0.09 })
		box("posts", { side * 0.7, 0.45, 0.24 }, { 0.09, 0.95, 0.08 }, { turn = { 8, 0, 0 } })
		box("beams", { side * 0.7, 0.4, 0.03 }, { 0.08, 0.08, 0.5 })
	end
	make("models/bench.glb", {})
	-- A post at both ends. Where two pieces meet, the smaller one is inside the other.
	box("posts", { -1.5, 0.5, 0 }, { 0.13, 1.35, 0.13 }, { bevel = 0.025 })
	box("posts", { 1.5, 0.49, 0 }, { 0.115, 1.33, 0.115 }, { bevel = 0.025 })
	for i = 0, 1 do
		rod("beams", { 0, 0.45 + i * 0.42, 0.03 }, { 0.085, 3.05, 0.085 }, { turn = { 0, 0, 90 + (i - 0.5) * 1.6 }, sides = 9, narrow = 0.85 })
	end
	make("models/fence.glb", {})

	-- A wide board. What is on it is a picture, `decals/board.bsdecal`.
	for _, side in { -1, 1 } do
		box("posts", { side * 0.86, 1.1, 0 }, { 0.12, 2.5, 0.12 })
		box("planks", { 0, 2.44, side * 0.18 }, { 2.15, 0.035, 0.44 }, { turn = { side * 28, 0, 0 } })
	end
	box("planks", { 0, 1.5, 0 }, { 1.62, 1.28, 0.05 })
	for _, y in { 0.86, 2.14 } do
		box("beams", { 0, y, 0.02 }, { 1.72, 0.07, 0.09 })
	end
	make("models/board.glb", {})

	-- A signpost with three arrows. The words on them are pictures too.
	box("posts", { 0, 1.2, 0 }, { 0.12, 2.7, 0.12 }, { bevel = 0.02 })
	rod("posts", { 0, 2.6, 0 }, { 0.17, 0.12, 0.17 }, { sides = 8, narrow = 0.2 })
	for i, turn in { -14, 116, 165 } do
		local around = math.rad(turn)
		add({ form = "outline", look = "white", at = { math.cos(around) * 0.08, 2.42 - i * 0.3, -math.sin(around) * 0.08 }, turn = { 0, turn, 0 }, size = { 1, 1, 0.035 }, bevel = 0.006,
			outline = { { -0.12, 0 }, { 0.86, 0 }, { 1.0, 0.12 }, { 0.86, 0.24 }, { -0.12, 0.24 } } })
	end
	make("models/signpost.glb", { WHITE })

	-- Clover: leaves in threes close to the ground, and white heads.
	for i = 0, 15 do
		local around, far = i * 2.4, 0.03 + 0.031 * i ^ 0.62
		local x, z, y = math.cos(around) * far, math.sin(around) * far, 0.045 + 0.03 * math.noise(i * 1.7, 2.2)
		for leaf = 0, 2 do
			local turn = around + leaf * 2.094
			rod("leaf", { x + math.cos(turn) * 0.013, y, z + math.sin(turn) * 0.013 }, { 0.026, 0.002, 0.024 }, { turn = { 14 * math.sin(turn), 0, -14 * math.cos(turn) }, sides = 6, bevel = 0 })
		end
	end
	do
		local around = 0.7
		rod("stem", { math.cos(around) * 0.07, 0.05, math.sin(around) * 0.07 }, { 0.004, 0.1, 0.004 }, { sides = 3, bevel = 0 })
		rod("head", { math.cos(around) * 0.07, 0.108, math.sin(around) * 0.07 }, { 0.024, 0.022, 0.024 }, { sides = 6, narrow = 0.6, bevel = 0 })
	end
	make("models/clover.glb", {
		{ name = "leaf", color = { 0.1, 0.2, 0.05 }, roughness = 0.8 }, { name = "stem", color = { 0.1, 0.17, 0.05 }, roughness = 0.9 },
		{ name = "head", color = { 0.62, 0.58, 0.54 }, roughness = 0.9 },
	})
end

-- What lights the lamps: a stick with a wick at its end.
rod("stick", { 0, 0, -0.1 }, { 0.02, 0.36, 0.02 }, { turn = { 90, 0, 0 }, sides = 7, bevel = 0 })
rod("wick", { 0, 0, -0.29 }, { 0.026, 0.035, 0.026 }, { turn = { 90, 0, 0 }, sides = 7, bevel = 0 })
make("models/lighter.glb", { { name = "stick", color = { 0.4, 0.27, 0.13 }, roughness = 0.8 }, { name = "wick", color = { 0.03, 0.025, 0.02 }, roughness = 1 } })
