--!strict
-- Puts the houses, the jetty, the roads and the lamps where they belong.
local WOOD = { { on = "beams", file = "materials/beams.bsmat" }, { on = "posts", file = "materials/posts.bsmat" }, { on = "planks", file = "materials/deck.bsmat" } }
local HOUSE = {
	{ on = "plaster", file = "materials/warm_plaster.bsmat" }, { on = "stones", file = "materials/stones.bsmat" },
	{ on = "beams", file = "materials/beams.bsmat" }, { on = "posts", file = "materials/posts.bsmat" }, { on = "roof", file = "materials/roof.bsmat" },
	{ on = "log", file = "materials/log.bsmat" },
}
local SHED = {
	{ on = "planks", file = "materials/boards.bsmat" }, { on = "sheet", file = "materials/sheet.bsmat" },
	{ on = "beams", file = "materials/beams.bsmat" }, { on = "posts", file = "materials/posts.bsmat" }, { on = "stones", file = "materials/stones.bsmat" },
}
local BOAT = { { on = "boat", file = "materials/boat_paint.bsmat" }, WOOD[1], WOOD[3] }
local FERRY = {
	{ on = "planks", file = "materials/ferry_deck.bsmat" }, { on = "hull", file = "materials/hull.bsmat" }, { on = "bottom", file = "materials/bottom.bsmat" },
	{ on = "white", file = "materials/white_paint.bsmat" }, { on = "red", file = "materials/red_paint.bsmat" }, { on = "varnish", file = "materials/varnish.bsmat" },
}
local function put(name: string, model: string, at: { number }, turn: number, wears: { any }?, more: { [string]: any }?): number
	local what: { [string]: any } = {
		name = name, at = at, turn = { 0, turn, 0 },
		model = { file = model, materials = wears }, collider = { shape = "mesh" },
	}
	for key, value in more or {} do
		what[key] = value
	end
	return object.create(what).id
end
local function high(x: number, z: number): number
	return ground.height({ at = { { x, z } } }).heights[1]
end

-- Level ground below the houses and where the ferry lands.
for _, place in { { 15, 24, 9 }, { -14, 14, 8 }, { 0, 16, 8 } } do
	ground.shape({ tool = "flatten", through = { { place[1], place[2] } }, radius = place[3], hardness = 0.6, height = 1.5, strength = 8, seconds = 3 })
end
-- And on top of the headland.
ground.shape({ tool = "flatten", through = { { 37, 15 } }, radius = 4.5, hardness = 0.5, height = 6.6, strength = 8, seconds = 3 })
local house = put("Ferry House", "models/ferry_house.glb", { 15, 1.42, 24 }, -50, HOUSE)
object.create({ name = "Smoke", at = { -2.6, 8.15, -0.7 }, parent = house, effect = { file = "effects/smoke.bsfx" } })
put("Boat Shed", "models/boat_shed.glb", { -14, 1.45, 14 }, -20, SHED)

local jetty = object.create({ name = "Jetty", at = { 0, 1.42, 0 } }).id
for i = 0, 6 do
	put(`Jetty {i + 1}`, "models/jetty.glb", { 0, 0, 9 - i * 4 }, 0, WOOD, { parent = jetty })
end
put("Jetty Head", "models/jetty_head.glb", { 0, 0, -19.5 }, 0, WOOD, { parent = jetty })

-- The road goes on to the planks of the jetty.
local function way(name: string, through: { { number } }, how: { [string]: any }): number
	local id = path.create({ kind = "road", through = through, on_ground = true }).id
	object.rename({ id = id, name = name })
	object.change({ ids = { id }, path = how })
	return id
end
way("Road", { { 20, 0, 150 }, { 14, 0, 110 }, { 5, 0, 72 }, { 3.5, 0, 48 }, { 1.5, 0, 30 }, { 0, 0, 16 }, { 0, 0, 9.6 } }, {
	width = 2.7,
	road = { lies = "shape", fade = 5, wider = 0.35, paint = "Shore", surface = false },
})
-- Where the wheels go, and puddles in the ruts.
local ROAD = { { 14, 110 }, { 9.2, 90 }, { 5, 72 }, { 4.0, 60 }, { 3.5, 48 }, { 2.7, 40 }, { 1.5, 30 }, { 0.75, 23 }, { 0.2, 16.5 } }
local marks = {}
local function mark(file: string, x: number, z: number, turn: number, size: number?)
	table.insert(marks, object.create({ name = "Mark", at = { x, high(x, z), z }, turn = { 0, turn, 0 }, decal = { file = `decals/{file}.bsdecal`, size = size or 1 } }).id)
end
for i = 1, #ROAD - 1 do
	local from, to = ROAD[i], ROAD[i + 1]
	local dx, dz = to[1] - from[1], to[2] - from[2]
	local long = math.sqrt(dx * dx + dz * dz)
	for piece = 0, math.floor(long / 3.6) do
		local along = piece * 3.6 / long
		mark("ruts", from[1] + dx * along, from[2] + dz * along, math.deg(math.atan2(dx, dz)))
	end
end
for _, at in { { 2.0, 40.6, 40, 0.62 }, { 2.75, 33.4, 10, 0.5 }, { 0.4, 26.2, 75, 0.7 }, { 2.2, 52, 20, 0.8 } } do
	mark("puddle", at[1], at[2], at[3], at[4])
end
mark("trodden", 10.2, 28.2, -50, 1.1)
mark("trodden", -11.3, 18.0, -20, 1.2)
object.group({ ids = marks, name = "Marks" })
-- Paths that people have trodden: to the door, up to the headland, and along the beach to the spit.
local TRODDEN = { width = 1.3, road = { lies = "shape", fade = 2.2, wider = 0.5, paint = "Earth", surface = false } }
way("Path to the Door", { { 1.6, 0, 30.5 }, { 6, 0, 30.6 }, { 10.6, 0, 27.9 } }, { width = 1.5, road = { lies = "shape", fade = 2, wider = 0.6, paint = "Shore", surface = false } })
way("Path to the Headland", { { 6, 0, 30.6 }, { 11, 0, 33.4 }, { 19, 0, 34.5 }, { 27, 0, 31 }, { 32, 0, 25 }, { 36, 0, 17 } }, TRODDEN)
way("Path to the Spit", { { 0, 0, 13.5 }, { -5, 0, 7.4 }, { -14, 0, 4.4 }, { -24, 0, 4.4 }, { -32, 0, 3 }, { -36, 0, -6 }, { -38, 0, -13.5 } }, TRODDEN)

-- The lamps: one prefab with a foot of stone, one for the jetty.
for name, model in { lamp = "models/lamp_post.glb", lamp_on_planks = "models/lamp_jetty.glb" } do
	prefab.write({ name = name, objects = {
		{ node = 1, name = "Lamp", tags = { "lamp" }, collider = { shape = "mesh" }, model = { file = model, materials = {
			WOOD[1], WOOD[2], if name == "lamp" then { on = "stones", file = "materials/stones.bsmat" } else nil } } },
		-- The flame is below its hood, where neither the cage nor the plate throws a shadow.
		{ node = 2, parent = 1, name = "Light", at = { 0.6, 1.82, 0 }, tags = { "flame" }, script = { file = "scripts/flame.luau" },
			light = { color = { 1, 0.62, 0.28 }, intensity = 26, range = 15, size = 0.16, shadows = true } },
	} })
end
-- By the road, at the landing, on the headland, on the spit, and at the end of the jetty.
for _, place in {
	{ 6.6, 38, 180, "by the road" }, { -3.7, 14.6, 0, "at the landing" }, { 38.6, 14.2, 180, "on the headland" },
	{ -38.6, -14.2, 0, "at the end of the spit" }, { 2.75, -19.6, 180, "at the end of the jetty" },
} :: { { any } } do
	local jetty_end = place[1] == 2.75
	local lamp = prefab.place({ name = if jetty_end then "lamp_on_planks" else "lamp",
		at = { place[1], if jetty_end then 1.46 else high(place[1], place[2]), place[2] }, turn = { 0, place[3], 0 } })
	-- The display says this name of the next one.
	object.rename({ id = lamp.id, name = `Lamp {place[4]}` })
end

put("Bench", "models/bench.glb", { -4.4, high(-4.4, 12.0), 12.0 }, 8, WOOD)
put("Bench on the Headland", "models/bench.glb", { 35.4, high(35.4, 13.2), 13.2 }, 25, WOOD)
-- What stands on a wall or a board looks along the way its picture faces.
local function picture(file: string, at: { number }, turn: number, number: number?)
	object.create({ name = "Picture", at = at, turn = { 90, turn, 0 }, decal = { file = `decals/{file}.bsdecal`, picture = number or 0 } })
end
put("Board", "models/board.glb", { 7.0, high(7.0, 21.0), 21.0 }, -36, WOOD)
picture("board", { 7.0 + 0.03 * math.sin(math.rad(-36)), high(7.0, 21.0) + 1.5, 21.0 + 0.03 * math.cos(math.rad(-36)) }, -36)
local post = { 4.6, high(4.6, 33.4), 33.4 }
put("Signpost", "models/signpost.glb", post, 0, { WOOD[2] })
for i, turn in { -14, 116, 165 } do
	local t = math.rad(turn)
	for side = 0, 1 do
		local out = if side == 0 then 0.02 else -0.02
		picture("signs", {
			post[1] + math.cos(t) * 0.45 + math.sin(t) * out, post[2] + 2.54 - i * 0.3, post[3] - math.sin(t) * 0.45 + math.cos(t) * out,
		}, turn + side * 180, i - 1)
	end
end
put("Rowing Boat", "models/rowing_boat.glb", { 6.8, high(6.8, 5.6) + 0.02, 5.6 }, 24, BOAT)
put("Moored Boat", "models/rowing_boat.glb", { -2.4, -0.16, -8 }, -4, BOAT)
local ferry = put("Ferry", "models/ferry.glb", { 0, 0, -28.4 }, 180, FERRY)
put("Ramp", "models/ferry_ramp.glb", { 0, 1.02, -6.02 }, 0, { FERRY[1], FERRY[2] }, { parent = ferry, collider = { shape = "mesh", body = "kinematic" } })

-- High grass where no scythe comes: along walls and fences, and around posts.
local function rough(through: { { number } }, radius: number)
	ground.shape({ tool = "paint", layer = "Meadow", amount = 1, through = through, radius = radius, hardness = 0.5, strength = 12, seconds = 1 })
end
local function around(x: number, z: number, turn: number, wide: number, deep: number): { { number } }
	local t, all = math.rad(turn), {}
	for i, at in { { -1, -1 }, { 1, -1 }, { 1, 1 }, { -1, 1 }, { -1, -1 } } do
		local dx, dz = at[1] * wide / 2, at[2] * deep / 2
		all[i] = { x + dx * math.cos(t) + dz * math.sin(t), z - dx * math.sin(t) + dz * math.cos(t) }
	end
	return all
end
local walls = around(15, 24, -50, 9.4, 6.8)
rough({ walls[4], walls[1], walls[2], walls[3] }, 1.0)
rough(around(-14, 14, -20, 7.6, 9.4), 1.0)
for _, side in { -2.75, 2.75 } do
	local line = {}
	for i = 1, 6 do
		line[i] = { ROAD[i][1] + side, ROAD[i][2] }
	end
	rough(line, 0.9)
end
for _, at in { { 6.9, 38.2 }, { -3.9, 14.6 }, { 38.8, 14.4 }, { 4.8, 33.7 }, { 7.6, 20.6 }, { -5, 12 }, { 7, 5.6 } } do
	rough({ at }, 1.0)
end
-- Bare earth at the sides of the road and where people cut the corner.
for i = 0, 44 do
	local part = 1 + i / 44 * 6.9
	local from, to = ROAD[math.floor(part)], ROAD[math.floor(part) + 1]
	local t = part % 1
	local side = if i % 2 == 0 then -1.95 else 1.95
	ground.shape({ tool = "paint", layer = "Earth", amount = 0.55 + 0.4 * math.noise(i * 1.9, 7), through = { { from[1] + (to[1] - from[1]) * t + side + 0.5 * math.noise(i * 2.7, 3), from[2] + (to[2] - from[2]) * t } }, radius = 0.95 + 0.5 * math.noise(i * 3.3, 9), hardness = 0.3, strength = 9, seconds = 1 })
end
