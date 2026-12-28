--!strict
-- Somebody who walks in the wood. The camera is their eyes.
local settings = parameters({ walk = 1.9, run = 5, eyes = 0.72 })
local state = persist({ found = 0 })
-- What an axe is for. Each has a prefab that lies down.
local trees = { "ash_a", "ash_b", "ash_c", "fir_a", "fir_b", "fir_c", "fir_small_a", "fir_small_b", "pine_a", "pine_c" }

-- Takes the nearest tree within reach of an axe away and lets one fall in its place.
local function chop(ahead: vector)
	for _, plant in plants.near(entity.position + ahead * 0.8, 1.6) do
		if table.find(trees, plant.kind) then
			plants.clear(plant.at, 0.1, plant.kind)
			local tree = world.spawn(`felled_{plant.kind}`, plant.at + vector.create(0, 0.15, 0), {
				rotation = vector.create(0, plant.turn, 0),
				scale = vector.one * plant.size,
			})
			-- Over it goes, away from whoever did it.
			tree.spin = vector.create(ahead.z, 0, -ahead.x) * 0.35
			return
		end
	end
end

function control(dt: number)
	local yaw = (entity:get("yaw") or 0) - input.value("look_x") * 0.22 - input.value("turn_x") * dt * 2.4
	local pitch = (entity:get("pitch") or 0) - input.value("look_y") * 0.22 - input.value("turn_y") * dt * 1.6
	entity:set("yaw", yaw)
	entity:set("pitch", math.clamp(pitch, -1.4, 1.4))
	local ahead = vector.create(-math.sin(yaw), 0, -math.cos(yaw))
	local right = vector.create(-ahead.z, 0, ahead.x)

	if input.pressed("chop") and net.is_server() then
		chop(ahead)
	end

	local way = right * input.value("move_x") - ahead * input.value("move_z")
	if vector.magnitude(way) > 1 then
		way = vector.normalize(way)
	end
	local speed = if input.down("run") then settings.run else settings.walk
	entity.velocity = way * speed + vector.create(0, entity.velocity.y, 0)

	for _, mushroom in world.find_all("mushroom") do
		if vector.magnitude(mushroom.position - entity.position) < 1.5 then
			mushroom:destroy()
			state.found += 1
			if state.found == 5 then
				game.win("That will do for dinner.")
			end
		end
	end
end

function frame_update(_dt: number)
	local eyes = world.find("Eyes")
	if eyes then
		local yaw, pitch = entity:get("yaw") or 0, entity:get("pitch") or 0
		eyes.position = entity.position + vector.create(0, settings.eyes, 0)
		eyes:look_at(eyes.position + vector.create(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch)))
	end
	ui.text("found", `Mushrooms {state.found} of 5`, { x = 0.03, y = 0.04, size = 0.032 })
end
