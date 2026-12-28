--!strict
-- Puts the houses, the jetty, the road and the lamps where they belong.
local WOOD = { { on = "beams", file = "materials/beams.bsmat" }, { on = "planks", file = "materials/deck.bsmat" } }
local HOUSE = {
	{ on = "plaster", file = "materials/warm_plaster.bsmat" }, { on = "stones", file = "materials/stones.bsmat" },
	{ on = "beams", file = "materials/beams.bsmat" }, { on = "roof", file = "materials/roof.bsmat" },
}
local SHED = {
	{ on = "planks", file = "materials/boards.bsmat" }, { on = "sheet", file = "materials/sheet.bsmat" },
	{ on = "beams", file = "materials/beams.bsmat" }, { on = "stones", file = "materials/stones.bsmat" },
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
for _, place in { { -13, 22, 9 }, { 14, 15, 8 }, { 1, 16, 8 } } do
	ground.shape({ tool = "flatten", through = { { place[1], place[2] } }, radius = place[3], hardness = 0.6, height = 1.5, strength = 8, seconds = 3 })
end
put("Ferry House", "models/ferry_house.glb", { -13, 1.42, 22 }, 14, HOUSE)
put("Boat Shed", "models/boat_shed.glb", { 14, 1.45, 14 }, -8, SHED)

local jetty = object.create({ name = "Jetty", at = { 0, 1.42, 0 } }).id
for i = 0, 6 do
	put(`Jetty {i + 1}`, "models/jetty.glb", { 0, 0, 9 - i * 4 }, 0, WOOD, { parent = jetty })
end
put("Jetty Head", "models/jetty_head.glb", { 0, 0, -19 }, 0, WOOD, { parent = jetty })

local road = path.create({ kind = "road", through = { { 20, 0, 150 }, { 14, 0, 110 }, { 5, 0, 72 }, { 3.5, 0, 48 }, { 1.5, 0, 30 }, { 0, 0, 13 } }, on_ground = true }).id
object.rename({ id = road, name = "Road" })
object.change({ ids = { road }, path = {
	width = 3.6,
	road = { lies = "shape", fade = 5, wider = 0.6, paint = "Shore", surface = false },
	rows = {
		{ model = "models/fence.glb", material = "materials/beams.bsmat", every = 3, side = -3.1, gaps = { 40, 26 }, ground = true, turn = 90, fit = true },
		{ model = "models/fence.glb", material = "materials/beams.bsmat", every = 3, side = 3.1, gaps = { 40, 34 }, ground = true, turn = 90, fit = true },
	},
} })

-- The lamps: one prefab, five copies.
prefab.write({ name = "lamp", objects = {
	{ node = 1, name = "Lamp", tags = { "lamp" }, collider = { shape = "mesh" }, model = { file = "models/lamp_post.glb", materials = {
		{ on = "beams", file = "materials/beams.bsmat" }, { on = "stones", file = "materials/stones.bsmat" } } } },
	-- The flame is below its hood, where neither the cage nor the plate throws a shadow.
	{ node = 2, parent = 1, name = "Light", at = { 0.6, 1.82, 0 }, tags = { "flame" }, script = { file = "scripts/flame.luau" },
		light = { color = { 1, 0.62, 0.28 }, intensity = 26, range = 15, size = 0.16, shadows = true } },
} })
for i, place in { { 2.6, 12.5, 180 }, { -5.5, 24, 0 }, { 8.6, 20.5, 180 }, { 6.8, 37, 180 }, { 2.6, -17.6, 180 } } do
	local y = if place[2] < 0 then 1.44 else high(place[1], place[2])
	prefab.place({ name = "lamp", at = { place[1], y, place[2] }, turn = { 0, place[3], 0 } })
end

put("Bench", "models/bench.glb", { -4.6, high(-4.6, 12.6), 12.6 }, 8, WOOD)
put("Board", "models/board.glb", { -3.0, high(-3, 15.5), 15.5 }, 20, WOOD)
put("Rowing Boat", "models/rowing_boat.glb", { 7.4, high(7.4, 7.6) + 0.02, 7.6 }, 24, WOOD)
put("Moored Boat", "models/rowing_boat.glb", { -2.3, -0.1, -8 }, -4, WOOD)
put("Ferry", "models/ferry.glb", { 0, 0, -26.2 }, 180, { { on = "planks", file = "materials/deck.bsmat" } })
