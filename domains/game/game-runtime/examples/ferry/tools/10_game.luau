--!strict
-- The walker, the keeper, the ferry and its ways, the rules of the evening, and what is heard. The
-- scripts, menus and graphs are there already: `content.put` has written them.
content.put({ path = "levels/input.toml", value = { actions = {
	move_x = { "d", "-a", "pad:left_x" }, move_z = { "s", "-w", "pad:left_y" },
	look_x = { "mouse:x" }, look_y = { "mouse:y" },
	turn_x = { "pad:right_x", "right", "-left" }, turn_y = { "pad:right_y", "down", "-up" },
	run = { "shift", "pad:left_trigger" }, use = { "e", "pad:south" },
} } })
file.save({ path = "levels/input.toml" })
for name, path in {
	water = "sounds/water_1.ogg", wind = "sounds/wind_1.ogg", crickets = "sounds/crickets_1.ogg", engine = "sounds/engine_1.ogg",
	match = "sounds/match_1.wav", horn = "sounds/horn_1.ogg", bell = "sounds/bell_1.ogg", won = "sounds/won_1.ogg", lost = "sounds/lost_1.ogg",
	ui_press = "sounds/ui_press_1.wav", title = "menus/title.bsui", pause = "menus/pause.bsui", ["end"] = "menus/end.bsui",
	comes = "cutscenes/comes.bsseq", passes = "cutscenes/passes.bsseq",
} do
	file.add({ path = path, name = name })
end
local function high(x: number, z: number): number
	return ground.height({ at = { { x, z } } }).heights[1]
end

local FEET = { offset = { 0, 0.9, 0 }, shape = "capsule", radius = 0.32, height = 1.8, body = "character", friction = 0 }
local function figure(name: string, model: string, graph: string, at: { number }, turn: number, more: { [string]: any })
	local what: { [string]: any } = {
		name = name, at = { at[1], high(at[1], at[2]) + 0.05, at[2] }, turn = { 0, turn, 0 },
		model = { file = model, graph = graph }, collider = FEET,
	}
	for key, value in more do
		what[key] = value
	end
	object.create(what)
end
figure("Walker", "people/Gardener_Male_01.glb", "people/walker.bsanim", { 4.4, 43 }, 8, {
	tags = { "player" }, script = { file = "scripts/walker.luau" },
})
figure("Keeper", "people/Delivery_Male_01.glb", "people/keeper.bsanim", { -2.0, 18.6 }, 160, {
	walker = { speed = 1 }, mind = "minds/keeper.bsmind", script = { file = "scripts/keeper.luau" },
	senses = { sight = 9, angle = 200, near = 3, notice = 0.3, remember = 3, of = { "player" } },
})
object.create({ name = "Lighter", at = { 4.4, 3, 43 }, model = { file = "models/lighter.glb" } })
for _, thing in object.list({ name = "Lighter" }).objects do
	object.create({ name = "Small Flame", at = { 0, 0, -0.3 }, parent = thing.id, effect = { file = "effects/small_flame.bsfx" }, light = { color = { 1, 0.6, 0.26 }, intensity = 1.2, range = 3, size = 0.03 } })
end
object.create({ name = "Camera", at = { 4.8, 3.4, 46.5 }, camera = { fov = 58, near = 0.08, far = 900, active = true }, script = { file = "scripts/camera.luau" } })
object.create({ name = "Evening", at = { 0, 6, 30 }, script = { file = "scripts/evening.luau" } })
object.create({ name = "Display", at = { 0, 7, 30 }, script = { file = "scripts/display.luau" } })
for name, at in { by_board = { -2.2, 19.2 }, at_shore = { 2.6, 9.6 }, at_door = { 10.4, 28.0 }, at_jetty = { 0.2, 12.2 } } do
	object.create({ name = name, at = { at[1], high(at[1], at[2]), at[2] }, tags = { "place" } })
end

-- The ferry waits far out. A cutscene brings it in, or past.
object.create({ name = "Ending", at = { 0, 0, 0 }, script = { file = "scripts/ending.luau" }, sequence = { file = "cutscenes/comes.bsseq" } })
for _, name in { "Shore Camera", "Jetty Camera" } do
	object.create({ name = name, at = { 0, 12, -80 }, camera = { fov = 46, near = 0.1, far = 900 } })
end
-- Close to the two who meet, with the far shore out of focus, and a cool light that draws their edges.
object.create({ name = "Greeting Camera", at = { 0, 12, -80 }, camera = { fov = 33, near = 0.1, far = 900, focus = 4.5, stop = 1.6 } })
object.create({ name = "Rim Light", at = { -3.4, 4.6, -19.6 }, light = { color = { 0.6, 0.76, 1 }, intensity = 0, range = 11, size = 0.5 } })
for _, thing in object.list({ name = "Ferry" }).objects do
	if thing.name == "Ferry" then
		object.place({ ids = { thing.id }, at = { 52, 0, -104 }, turn = { 0, 135, 0 } })
		object.change({ ids = { thing.id }, collider = { shape = "mesh", body = "kinematic" }, script = { file = "scripts/ferry.luau" } })
		local function lamp(name: string, at: { number }, bright: number, range: number, shadows: boolean)
			object.create({ name = name, at = at, parent = thing.id, light = { color = { 1, 0.74, 0.44 }, intensity = bright, range = range, size = 0.2, shadows = shadows } })
		end
		lamp("Lamp in the Saloon", { 0, 2.75, 2.7 }, 9, 7, true)
		lamp("Lamp in the Wheelhouse", { 0, 4.6, 2.4 }, 3, 3.5, false)
		lamp("Lamp over the Deck", { 0, 5.2, 0.6 }, 26, 16, true)
		object.create({ name = "Passenger", at = { -0.7, 1.0, -3.6 }, parent = thing.id, model = { file = "people/Male_Adult_03.glb", graph = "people/keeper.bsanim" } })
	elseif thing.name == "Ferry House" then
		object.change({ ids = { thing.id }, tags = { "home" } })
		object.create({ name = "Light at the Door", at = { 0.42, 2.36, 3.13 }, parent = thing.id, tags = { "porch_light" }, light = { color = { 1, 0.66, 0.34 }, intensity = 9, range = 8, size = 0.12, shadows = true } })
		object.create({ name = "Light in the Room", at = { -2.0, 2.3, 0.4 }, parent = thing.id, tags = { "house_light" }, light = { color = { 1, 0.68, 0.36 }, intensity = 6, range = 7, size = 0.2, shadows = true } })
		object.create({ name = "Light in the Kitchen", at = { 2.4, 2.4, 0.2 }, parent = thing.id, tags = { "house_light" }, light = { color = { 1, 0.68, 0.36 }, intensity = 6, range = 7, size = 0.2, shadows = true } })
	end
end
for name, at in { ["Water at the Shore"] = { 0, 0.4, 3 }, ["Water at the Spit"] = { -36, 0.4, -10 }, ["Water at the Headland"] = { 40, 0.4, -2 } } do
	object.create({ name = name, at = at, sound = { file = "sounds/water_1.ogg", volume = 0.7, range = 42 } })
end
