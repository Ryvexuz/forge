--!strict
-- Puts the houses, the jetty, the roads and the lamps where they belong.
local WOOD = { { on = "beams", file = "materials/beams.bsmat" }, { on = "posts", file = "materials/posts.bsmat" }, { on = "planks", file = "materials/deck.bsmat" } }
local HOUSE = {
	{ on = "plaster", file = "materials/warm_plaster.bsmat" }, { on = "stones", file = "materials/stones.bsmat" },
	{ on = "beams", file = "materials/beams.bsmat" }, { on = "posts", file = "materials/posts.bsmat" }, { on = "roof", file = "materials/roof.bsmat" },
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
put("Ferry House", "models/ferry_house.glb", { 15, 1.42, 24 }, -50, HOUSE)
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
	width = 3.6,
	road = { lies = "shape", fade = 5, wider = 0.6, paint = "Shore", surface = false },
})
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
for _, place in { { 6.6, 38, 180 }, { -3.7, 14.6, 0 }, { 38.6, 14.2, 180 }, { -38.6, -14.2, 0 }, { 2.75, -19.6, 180 } } do
	local jetty_end = place[1] == 2.75
	prefab.place({ name = if jetty_end then "lamp_on_planks" else "lamp",
		at = { place[1], if jetty_end then 1.46 else high(place[1], place[2]), place[2] }, turn = { 0, place[3], 0 } })
end

put("Bench", "models/bench.glb", { -4.4, high(-4.4, 12.0), 12.0 }, 8, WOOD)
put("Bench on the Headland", "models/bench.glb", { 35.4, high(35.4, 13.2), 13.2 }, 25, WOOD)
put("Board", "models/board.glb", { -3.2, high(-3.2, 17.5), 17.5 }, 24, WOOD)
put("Rowing Boat", "models/rowing_boat.glb", { 6.8, high(6.8, 5.6) + 0.02, 5.6 }, 24, BOAT)
put("Moored Boat", "models/rowing_boat.glb", { -2.4, -0.16, -8 }, -4, BOAT)
local ferry = put("Ferry", "models/ferry.glb", { 0, 0, -28.4 }, 180, FERRY)
put("Ramp", "models/ferry_ramp.glb", { 0, 1.02, -6.02 }, 0, { FERRY[1], FERRY[2] }, { parent = ferry, collider = false })
