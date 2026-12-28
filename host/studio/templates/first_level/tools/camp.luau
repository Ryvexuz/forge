--!strict
-- Makes a small level out of nothing: a hill, three walls around a yard, lamps on their corners, a
-- figure to play with, a camera that follows it, and grass. Try it in an empty level.
--
-- One word can be given to it: how long the walls are, in metres.

local side = tonumber(arguments[1]) or 16
local half = side / 2

level.rename({ name = "Camp" })
world.change({ sun = { direction = { -0.4, -0.6, -0.3 }, intensity = 2 } })

-- The ground: a hill behind the yard, two layers that lie by how steep it is, and grass.
ground.create({ size = 80 })
ground.shape({
	tool = "raise",
	through = { { -25, -26 }, { 5, -30 } },
	radius = 14,
	strength = 5,
	seconds = 2,
})
ground.add_layer({ name = "Meadow", color = { 0.09, 0.16, 0.03 } })
ground.add_layer({ name = "Rock", color = { 0.2, 0.19, 0.17 } })
ground.paint_by_shape({ layer = "Rock", slope = { 25, 90 } })
plant.add({ name = "Grass", on = "Meadow" })

-- A block of stone that stands on `at`, as wide, high and deep as `size` says. Its model is one metre
-- each way.
local function block(name: string, at: vector, size: vector, parent: number?): number
	return object.create({
		name = name,
		at = at + vector.create(0, size.y / 2, 0),
		scale = size,
		parent = parent,
		model = { file = "models/block.glb" },
		collider = { shape = "box", size = { 1, 1, 1 } },
	}).id
end

local walls: { number } = {}
for i, way in { vector.create(0, 0, -1), vector.create(-1, 0, 0), vector.create(1, 0, 0) } do
	local size = vector.create(0.5, 2.5, 0.5) + vector.abs(vector.create(way.z, 0, way.x)) * side
	table.insert(walls, block(`Wall {i}`, way * half, size))
end
object.group({ ids = walls, name = "Walls" })

-- A post with a lamp on it, once as a prefab, and then a copy for each corner. Both go with an
-- object at the foot of the post, which is where a copy stands.
local foot = object.create({ name = "Lamp" }).id
block("Post", vector.zero, vector.create(0.2, 3, 0.2), foot)
object.create({
	name = "Light",
	at = { 0, 3.3, 0 },
	light = { color = { 1, 0.75, 0.45 }, intensity = 30, range = 14 },
	parent = foot,
})
prefab.make({ id = foot, name = "lamp" })
object.remove({ ids = { foot } })
for _, corner in { { -1, -1 }, { 1, -1 }, { -1, 1 }, { 1, 1 } } do
	prefab.place({ name = "lamp", at = vector.create(corner[1], 0, corner[2]) * (half - 1) })
end

local player = object.create({
	name = "Player",
	at = { 0, 1, 0 },
	model = { file = "models/player.glb", clip = "idle" },
	collider = { shape = "capsule", body = "character", radius = 0.4, height = 1.8, mass = 70 },
	script = { file = "scripts/player.luau" },
	tags = { "player" },
}).id
object.create({
	name = "Camera",
	at = { 0, 7, 8 },
	camera = true,
	script = { file = "scripts/camera.luau", params = { { name = "target", object = player } } },
})

local problems = level.check().problems
assert(#problems == 0, table.concat(problems, "\n"))
print(`{object.list({}).count} objects, {#walls} walls of {side} m, player {player}`)
