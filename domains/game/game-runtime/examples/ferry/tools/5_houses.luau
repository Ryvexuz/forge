--!strict
-- The buildings, the jetty, the lamps and the ferry, out of simple shapes.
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
local GLASS = { name = "glass", color = { 0.03, 0.035, 0.04 }, roughness = 0.12 }
local FRAME = { name = "frame", color = { 0.62, 0.6, 0.55 }, roughness = 0.6 }
local DOOR = { name = "door", color = { 0.07, 0.13, 0.12 }, roughness = 0.55 }
local IRON = { name = "iron", color = { 0.03, 0.032, 0.035 }, roughness = 0.45, metal = 0.6 }
local function make(path: string, looks: { any })
	local made = model.make({ path = path, parts = parts, looks = looks, replace = true })
	print(path, made.triangles, made.low, made.high)
	parts = {}
end

-- A window in a wall whose outside is at `z`, seen from the front. `side` turns it to a gable.
local function window(x: number, y: number, z: number, wide: number, high: number, turn: number?)
	local around = math.rad(turn or 0)
	local function put(look: string, dx: number, dy: number, dz: number, size: { number })
		box(look, {
			x + dx * math.cos(around) + dz * math.sin(around), y + dy, z - dx * math.sin(around) + dz * math.cos(around),
		}, size, { turn = { 0, turn or 0, 0 }, bevel = 0.006 })
	end
	put("glass", 0, 0, -0.1, { wide, high, 0.03 })
	put("frame", 0, high / 2 + 0.03, -0.04, { wide + 0.16, 0.09, 0.14 })
	put("frame", 0, -high / 2 - 0.04, 0.0, { wide + 0.24, 0.07, 0.26 })
	put("frame", -wide / 2 - 0.03, 0, -0.05, { 0.08, high, 0.12 })
	put("frame", wide / 2 + 0.03, 0, -0.05, { 0.08, high, 0.12 })
	put("frame", 0, 0, -0.07, { 0.045, high, 0.05 })
	put("frame", 0, high * 0.12, -0.07, { wide, 0.045, 0.05 })
end

-- The ferry house: stone below, plaster above, a steep roof with a chimney, and a porch.
do
	local wide, deep, wall = 8.4, 5.8, 3.0
	local x, z = wide / 2, deep / 2
	-- Long sides with a door and windows, and gables up to the roof.
	box("plaster", { 0, wall / 2 + 0.3, z - 0.15 }, { wide, wall, 0.3 }, { openings = {
		{ at = { 1.2, 0 }, size = { 1.05, 2.15 } }, { at = { -2.2, 0.95 }, size = { 1.1, 1.2 } }, { at = { 3.1, 0.95 }, size = { 0.9, 1.2 } },
	} })
	box("plaster", { 0, wall / 2 + 0.3, -z + 0.15 }, { wide, wall, 0.3 }, { openings = {
		{ at = { -2.2, 0.95 }, size = { 1.1, 1.2 } }, { at = { 1.8, 0.95 }, size = { 1.1, 1.2 } },
	} })
	for _, side in { -1, 1 } do
		add({ form = "outline", look = "plaster", at = { side * (x - 0.15), 0.3, 0 }, turn = { 0, 90, 0 }, size = { 1, 1, 0.3 }, bevel = 0.015,
			outline = { { -z + 0.3, 0 }, { z - 0.3, 0 }, { z - 0.3, wall }, { 0, wall + 2.9 }, { -z + 0.3, wall } },
			openings = { { at = { 0, 0.95 }, size = { 1.1, 1.2 } }, { at = { 0, 3.35 }, size = { 0.7, 0.9 } } } })
		window(side * x, 0.3 + 0.95 + 0.6, 0, 1.1, 1.2, side * 90)
		window(side * x, 0.3 + 3.35 + 0.45, 0, 0.7, 0.9, side * 90)
	end
	window(-2.2, 1.85, z, 1.1, 1.2)
	window(3.1, 1.85, z, 0.9, 1.2)
	window(-2.2, 1.85, -z, 1.1, 1.2, 180)
	window(1.8, 1.85, -z, 1.1, 1.2, 180)
	-- The foot, and stones on the corners.
	box("stones", { 0, 0, 0 }, { wide + 0.24, 0.8, deep + 0.24 }, { bevel = 0.04 })
	box("stones", { -1.85, 0.42, z + 0.06 }, { 4.9, 0.75, 0.12 }, { bevel = 0.03 })
	box("stones", { 3.05, 0.42, z + 0.06 }, { 2.5, 0.75, 0.12 }, { bevel = 0.03 })
	-- The door.
	box("door", { 1.2, 0.3 + 1.06, z - 0.16 }, { 1.0, 2.1, 0.08 })
	for i = -2, 2 do
		box("door", { 1.2 + i * 0.19, 0.3 + 1.06, z - 0.115 }, { 0.17, 2.06, 0.03 }, { bevel = 0.008 })
	end
	box("iron", { 1.56, 1.35, z - 0.07 }, { 0.12, 0.03, 0.05 })
	box("beams", { 1.2, 2.5, z + 0.02 }, { 1.4, 0.16, 0.16 })
	box("stones", { 1.2, 0.12, z + 0.45 }, { 1.7, 0.3, 0.8 }, { bevel = 0.03 })
	-- The roof: two slabs, the boards below its edges, and a ridge.
	local run = z + 0.5
	local slope = math.deg(math.atan2(2.9, z))
	local long = math.sqrt(run * run + (run * 2.9 / z) ^ 2)
	for _, side in { -1, 1 } do
		local tilt = math.rad(slope)
		local mid = { 0, 0.3 + wall + 2.9 + 0.12 - math.sin(tilt) * long / 2, side * math.cos(tilt) * long / 2 }
		box("roof", mid, { wide + 1.0, 0.14, long }, { turn = { side * slope, 0, 0 }, bevel = 0.02 })
		for _, gable in { -1, 1 } do
			box("beams", { gable * (x + 0.46), mid[2] - 0.12, mid[3] }, { 0.06, 0.24, long - 0.04 }, { turn = { side * slope, 0, 0 } })
		end
		box("beams", { 0, 0.3 + wall - 0.42, side * (z + 0.47) }, { wide + 0.9, 0.16, 0.05 })
	end
	box("roof", { 0, 0.3 + wall + 2.9 + 0.17, 0 }, { wide + 1.02, 0.14, 0.34 }, { bevel = 0.05 })
	box("stones", { -2.6, 6.4, -0.7 }, { 0.8, 2.6, 0.7 }, { bevel = 0.03 })
	box("stones", { -2.6, 7.66, -0.7 }, { 0.96, 0.16, 0.86 }, { bevel = 0.03 })
	-- The porch over the door.
	for _, side in { -1, 1 } do
		box("beams", { 1.2 + side * 1.1, 1.35, z + 1.35 }, { 0.13, 2.4, 0.13 })
		box("beams", { 1.2 + side * 1.1, 2.62, z + 0.7 }, { 0.12, 0.14, 1.5 })
	end
	box("beams", { 1.2, 2.6, z + 1.35 }, { 2.5, 0.16, 0.14 })
	box("roof", { 1.2, 2.96, z + 0.82 }, { 2.8, 0.1, 1.9 }, { turn = { 17, 0, 0 } })
	make("models/ferry_house.glb", { GLASS, FRAME, DOOR, IRON })
end

-- The boat shed: boards on a frame, open to the water.
do
	local wide, deep, wall = 6.4, 8.2, 3.1
	local x, z = wide / 2, deep / 2
	for _, side in { -1, 1 } do
		box("planks", { side * x, wall / 2 + 0.1, 0 }, { 0.08, wall, deep })
		for i = -2, 2 do
			box("beams", { side * (x - 0.1), wall / 2 + 0.1, i * (z - 0.1) / 2 }, { 0.16, wall, 0.16 })
		end
		box("beams", { side * (x - 0.1), wall + 0.1, 0 }, { 0.2, 0.2, deep + 0.3 })
	end
	add({ form = "outline", look = "planks", at = { 0, 0.1, z }, size = { 1, 1, 0.08 }, outline = { { -x, 0 }, { x, 0 }, { x, wall }, { 0, wall + 1.9 }, { -x, wall } },
		openings = { { at = { -1.4, 0 }, size = { 1.1, 2.1 } }, { at = { 1.2, 1.1 }, size = { 1.2, 0.9 } } } })
	add({ form = "outline", look = "planks", at = { 0, 0.1, -z }, size = { 1, 1, 0.08 }, outline = { { -x, wall }, { x, wall }, { 0, wall + 1.9 } } })
	window(1.2, 0.1 + 1.1 + 0.45, z + 0.04, 1.2, 0.9)
	for i = -2, 2 do
		box("beams", { 0, wall + 0.2, i * (z - 0.1) / 2 }, { wide, 0.18, 0.16 })
	end
	local slope = math.deg(math.atan2(1.9, x))
	local long = math.sqrt((x + 0.5) ^ 2 + ((x + 0.5) * 1.9 / x) ^ 2)
	for _, side in { -1, 1 } do
		local tilt = math.rad(slope)
		local mid = { side * math.cos(tilt) * long / 2, 0.1 + wall + 1.9 + 0.12 - math.sin(tilt) * long / 2, 0 }
		box("sheet", mid, { long, 0.05, deep + 0.9 }, { turn = { 0, 0, -side * slope } })
		for i = -3, 3 do
			box("beams", { mid[1], mid[2] - 0.09, i * (z + 0.2) / 3 }, { long - 0.1, 0.12, 0.08 }, { turn = { 0, 0, -side * slope } })
		end
	end
	box("sheet", { 0, wall + 2.14, 0 }, { 0.3, 0.05, deep + 0.92 })
	box("stones", { 0, -0.1, 0 }, { wide + 0.3, 0.5, deep + 0.3 }, { bevel = 0.04 })
	make("models/boat_shed.glb", { GLASS, FRAME })
end

-- A piece of the jetty, four metres long, and its head.
local function jetty(path: string, wide: number, long: number, posts: { { number } })
	local count = math.floor(long / 0.2)
	for i = 1, count do
		local lean = math.noise(i * 1.7, wide, 3)
		box("planks", { lean * 0.03, 0.02 + lean * 0.01, -long / 2 + (i - 0.5) * 0.2 }, { wide + math.noise(i * 2.3, 5) * 0.1, 0.05, 0.175 }, { turn = { 0, lean * 1.2, 0 }, bevel = 0.008 })
	end
	for _, side in { -1, 1 } do
		box("beams", { side * (wide / 2 - 0.25), -0.12, 0 }, { 0.14, 0.2, long })
	end
	for _, at in posts do
		add({ form = "cylinder", look = "beams", at = { at[1], -1.6 + at[3] / 2, at[2] }, size = { 0.22, 4.2 + at[3], 0.22 }, sides = 12, bevel = 0.02 })
	end
	for _, at in posts do
		if at[1] > 0 then
			box("beams", { 0, -0.3, at[2] }, { wide, 0.16, 0.12 })
		end
	end
	make(path, {})
end
jetty("models/jetty.glb", 2.4, 4, { { -1.15, -1.8, 0 }, { 1.15, -1.8, 0 } })
jetty("models/jetty_head.glb", 6, 4, { { -2.9, -1.8, 1.4 }, { 2.9, -1.8, 1.4 }, { -2.9, 1.8, 0.2 }, { 2.9, 1.8, 0.2 }, { 0, -1.8, 0 } })

-- A lamp on a post: the keeper lights it by hand.
do
	add({ form = "cylinder", look = "stones", at = { 0, 0.05, 0 }, size = { 0.62, 0.5, 0.62 }, sides = 10, narrow = 0.86, bevel = 0.03 })
	box("beams", { 0, 1.35, 0 }, { 0.15, 2.5, 0.15 }, { narrow = 0.85, bevel = 0.02 })
	box("beams", { 0.3, 2.5, 0 }, { 0.86, 0.1, 0.1 })
	box("beams", { 0.22, 2.24, 0 }, { 0.62, 0.07, 0.07 }, { turn = { 0, 0, 45 } })
	box("iron", { 0.6, 2.38, 0 }, { 0.02, 0.16, 0.02 }, { bevel = 0 })
	add({ form = "cylinder", look = "iron", at = { 0.6, 2.26, 0 }, size = { 0.3, 0.12, 0.3 }, sides = 6, narrow = 0.2 })
	add({ form = "cylinder", look = "lamp", at = { 0.6, 2.05, 0 }, size = { 0.19, 0.29, 0.19 }, sides = 6, narrow = 1.2 })
	add({ form = "cylinder", look = "iron", at = { 0.6, 1.89, 0 }, size = { 0.2, 0.05, 0.2 }, sides = 6 })
	for i = 0, 5 do
		local around = math.rad(i * 60)
		box("iron", { 0.6 + math.cos(around) * 0.115, 2.05, math.sin(around) * 0.115 }, { 0.016, 0.3, 0.016 }, { bevel = 0 })
	end
	make("models/lamp_post.glb", { IRON, { name = "lamp", color = { 0.5, 0.46, 0.38 }, roughness = 0.2 } })
end

-- A bench, a fence of three metres, and a board with a roof for the times of the ferry.
do
	for i = 0, 2 do
		box("planks", { 0, 0.46, -0.16 + i * 0.16 }, { 1.8, 0.045, 0.145 }, { bevel = 0.01 })
	end
	for i = 0, 1 do
		box("planks", { 0, 0.68 + i * 0.17, 0.27 + i * 0.03 }, { 1.8, 0.14, 0.04 }, { turn = { 10, 0, 0 }, bevel = 0.01 })
	end
	for _, side in { -1, 1 } do
		box("beams", { side * 0.7, 0.22, -0.12 }, { 0.09, 0.44, 0.09 })
		box("beams", { side * 0.7, 0.45, 0.24 }, { 0.09, 0.95, 0.08 }, { turn = { 8, 0, 0 } })
		box("beams", { side * 0.7, 0.4, 0.03 }, { 0.08, 0.08, 0.5 })
	end
	make("models/bench.glb", {})
	box("beams", { -1.5, 0.5, 0 }, { 0.12, 1.35, 0.12 }, { bevel = 0.02 })
	for i = 0, 1 do
		add({ form = "cylinder", look = "beams", at = { 0, 0.45 + i * 0.42, 0.03 }, size = { 0.085, 3.05, 0.085 }, turn = { 0, 0, 90 + (i - 0.5) * 1.6 }, sides = 9, narrow = 0.85 })
	end
	make("models/fence.glb", {})
	for _, side in { -1, 1 } do
		box("beams", { side * 0.62, 1.1, 0 }, { 0.11, 2.4, 0.11 })
		box("planks", { 0, 2.32, side * 0.17 }, { 1.65, 0.035, 0.42 }, { turn = { side * 28, 0, 0 } })
	end
	box("planks", { 0, 1.5, 0 }, { 1.14, 1.0, 0.05 })
	box("paper", { -0.24, 1.55, 0.032 }, { 0.42, 0.6, 0.008 }, { bevel = 0 })
	box("paper", { 0.27, 1.62, 0.032 }, { 0.36, 0.42, 0.008 }, { bevel = 0, turn = { 0, 0, -3 } })
	make("models/board.glb", { { name = "paper", color = { 0.62, 0.57, 0.46 }, roughness = 0.9 } })
end

-- The ferry: a flat boat with a ramp in front, a cabin and a lamp on a mast. It looks along -Z.
do
	local hull = { { -1.9, 0.95 }, { -1.55, -0.45 }, { 1.55, -0.45 }, { 1.9, 0.95 } }
	add({ form = "outline", look = "hull", outline = hull, size = { 1, 1, 8 }, at = { 0, 0, 0.4 }, bevel = 0.03 })
	for _, way in { -1, 1 } do
		add({ form = "outline", look = "hull", outline = { { -1.9, 0.95 }, { -1.6, 0.1 }, { 1.6, 0.1 }, { 1.9, 0.95 } }, size = { 1, 1, 1.2 }, at = { 0, 0, 0.4 + way * 4.55 }, bevel = 0.02 })
	end
	for i = 1, 36 do
		box("planks", { 0, 0.98, -4.1 + (i - 0.5) * 0.25 }, { 3.6, 0.05, 0.225 }, { bevel = 0.008 })
	end
	for _, side in { -1, 1 } do
		box("trim", { side * 1.86, 1.06, 0.4 }, { 0.12, 0.2, 10.0 }, { bevel = 0.02 })
		box("trim", { side * 1.84, 1.95, 0.6 }, { 0.06, 0.06, 7.4 })
		box("trim", { side * 1.84, 1.55, 0.6 }, { 0.04, 0.04, 7.4 })
		for i = 0, 6 do
			box("trim", { side * 1.84, 1.5, -3.05 + i * 1.22 }, { 0.06, 0.9, 0.06 })
		end
		for i = -1, 1 do
			add({ form = "cylinder", look = "rubber", at = { side * 1.98, 0.62, i * 2.6 + 0.4 }, size = { 0.62, 0.18, 0.62 }, turn = { 0, 0, 90 }, sides = 18, bevel = 0.05 })
		end
	end
	-- The cabin.
	box("cabin", { 0, 1.55, 3.2 }, { 2.2, 1.1, 2.0 }, { bevel = 0.03 })
	box("glass", { 0, 2.42, 3.2 }, { 2.06, 0.66, 1.86 }, { bevel = 0 })
	for _, sx in { -1, 1 } do
		for _, sz in { -1, 0, 1 } do
			box("cabin", { sx * 1.05, 2.42, 3.2 + sz * 0.95 }, { 0.1, 0.7, 0.1 })
		end
		box("cabin", { sx * 0.35, 2.42, 2.25 }, { 0.07, 0.7, 0.1 })
	end
	box("cabin", { 0, 2.82, 3.15 }, { 2.6, 0.1, 2.5 }, { bevel = 0.03 })
	add({ form = "cylinder", look = "iron", at = { 0, 3.6, 3.9 }, size = { 0.07, 1.6, 0.07 }, sides = 10 })
	add({ form = "cylinder", look = "lamp", at = { 0, 4.46, 3.9 }, size = { 0.18, 0.2, 0.18 }, sides = 10 })
	add({ form = "cylinder", look = "iron", at = { 0.7, 3.1, 3.7 }, size = { 0.16, 0.7, 0.16 }, sides = 12 })
	-- The ramp stands up while it is on its way.
	box("trim", { 0, 1.55, -4.55 }, { 3.2, 1.3, 0.08 }, { turn = { 14, 0, 0 }, bevel = 0.02 })
	make("models/ferry.glb", {
		{ name = "hull", color = { 0.035, 0.07, 0.085 }, roughness = 0.5 }, { name = "cabin", color = { 0.62, 0.6, 0.53 }, roughness = 0.5 },
		{ name = "trim", color = { 0.36, 0.07, 0.04 }, roughness = 0.5 }, { name = "rubber", color = { 0.02, 0.02, 0.02 }, roughness = 0.9 },
		GLASS, IRON, { name = "lamp", color = { 0.8, 0.76, 0.6 }, roughness = 0.2 },
	})
end

-- A rowing boat, narrow at both ends. Each piece ends as wide as the next one begins.
do
	local count, long = 24, 3.7
	local function wide(i: number): number
		local along = math.abs(i / count * 2 - 1)
		return 0.68 * (1 - along ^ 2.4) + 0.045
	end
	for i = 0, count - 1 do
		local back, front = wide(i), wide(i + 1)
		-- Outlines get smaller towards their front and back alike, so each half has its own piece.
		local most = math.max(back, front)
		local w, deep = most, 0.5 * (0.35 + 0.65 * most / 0.725)
		add({ form = "outline", look = "boat", size = { 1, 1, long / count + 0.012 }, at = { 0, 0.52, (i + 0.5) * long / count - long / 2 }, outline = {
			{ -w, 0 }, { -w * 0.88, -deep * 0.66 }, { -w * 0.4, -deep }, { w * 0.4, -deep }, { w * 0.88, -deep * 0.66 }, { w, 0 },
			{ w - 0.035, 0 }, { w * 0.88 - 0.04, -deep * 0.62 }, { w * 0.38, -deep + 0.04 }, { -w * 0.38, -deep + 0.04 }, { -w * 0.88 + 0.04, -deep * 0.62 }, { -w + 0.035, 0 },
		} })
	end
	for _, side in { -1, 1 } do
		box("boat", { 0, 0.36, side * long / 2 }, { 0.09, 0.5, 0.1 }, { turn = { side * 12, 0, 0 }, bevel = 0.02 })
	end
	for _, z in { -0.85, 0.05, 0.95 } do
		box("planks", { 0, 0.36, z }, { 1.16 - math.abs(z) * 0.26, 0.04, 0.26 })
	end
	for _, side in { -1, 1 } do
		add({ form = "cylinder", look = "beams", at = { side * 0.2, 0.44, 0.1 }, size = { 0.05, 2.6, 0.05 }, turn = { 90, side * 5, 0 }, sides = 9 })
	end
	make("models/rowing_boat.glb", { { name = "boat", color = { 0.1, 0.2, 0.23 }, roughness = 0.6 } })
end
