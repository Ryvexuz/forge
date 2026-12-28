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
figure("Walker", "people/Construction_Female_01.glb", "people/woman.bsanim", { 4.4, 43 }, 8, {
	tags = { "player" }, script = { file = "scripts/walker.luau" },
})
figure("Keeper", "people/Male_Adult_20.glb", "people/keeper.bsanim", { -2.2, 17.4 }, 160, {
	walker = { speed = 1 }, mind = "minds/keeper.bsmind", script = { file = "scripts/keeper.luau" },
	senses = { sight = 9, angle = 200, near = 3, notice = 0.3, remember = 3, of = { "player" } },
})
object.create({ name = "Camera", at = { 4.8, 3.4, 46.5 }, camera = { fov = 58, near = 0.08, far = 900, active = true }, script = { file = "scripts/camera.luau" } })
object.create({ name = "Evening", at = { 0, 6, 30 }, script = { file = "scripts/evening.luau" } })
object.create({ name = "Display", at = { 0, 7, 30 }, script = { file = "scripts/display.luau" } })
for name, at in { by_board = { -2.0, 17.6 }, at_shore = { -3.4, 10.4 }, at_door = { -9.6, 26.6 }, at_jetty = { 0.2, 12.2 } } do
	object.create({ name = name, at = { at[1], high(at[1], at[2]), at[2] }, tags = { "place" } })
end

-- The ferry waits far out, and there are two ways for it.
object.create({ name = "Way In", at = { 0, 0, 0 }, path = { width = 4, points = {
	{ at = { 118, 0, -176 } }, { at = { 60, 0, -128 } }, { at = { 14, 0, -84 } }, { at = { 0.6, 0, -50 } }, { at = { 0, 0, -26.2 } },
} } })
object.create({ name = "Way By", at = { 0, 0, 0 }, path = { width = 4, points = {
	{ at = { 118, 0, -176 } }, { at = { 60, 0, -104 } }, { at = { -10, 0, -82 } }, { at = { -90, 0, -110 } }, { at = { -160, 0, -150 } },
} } })
for _, thing in object.list({ name = "Ferry" }).objects do
	if thing.name == "Ferry" then
		object.place({ ids = { thing.id }, at = { 118, 0, -176 }, turn = { 0, 130, 0 } })
		object.change({ ids = { thing.id }, collider = { shape = "mesh", body = "kinematic" }, script = { file = "scripts/ferry.luau" } })
		object.create({ name = "Lamp on the Mast", at = { 0, 4.7, 3.9 }, parent = thing.id, light = { color = { 1, 0.78, 0.5 }, intensity = 40, range = 26, size = 0.2, shadows = false } })
	elseif thing.name == "Ferry House" then
		object.change({ ids = { thing.id }, tags = { "home" } })
		object.create({ name = "Light at the Door", at = { 1.2, 2.45, 5.0 }, parent = thing.id, tags = { "porch_light" }, light = { color = { 1, 0.66, 0.34 }, intensity = 9, range = 8, size = 0.12, shadows = true } })
	end
end
object.create({ name = "Water at the Shore", at = { 0, 0.4, 3 }, sound = { file = "sounds/water_1.ogg", volume = 0.7, range = 42 } })
