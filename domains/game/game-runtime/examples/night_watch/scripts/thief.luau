--!strict
-- Sneaks, runs, throws pebbles and takes the chest.
local settings = parameters({ sneak = 2, run = 4.6, loud = 9, throw = 11 })
local state = persist({ steps = 0, over = false })

local function finish()
	state.over = true
	world.broadcast("over")
end

function control(dt: number)
	local yaw = (entity:get("yaw") or 0) - input.value("look_x") * 0.22 - input.value("turn_x") * dt * 2.4
	local pitch = (entity:get("pitch") or -0.35) - input.value("look_y") * 0.22 - input.value("turn_y") * dt * 1.6
	entity:set("yaw", yaw)
	entity:set("pitch", math.clamp(pitch, -1.2, 0.2))
	local ahead = vector.create(-math.sin(yaw), 0, -math.cos(yaw))
	local right = vector.create(-ahead.z, 0, ahead.x)

	local way = right * input.value("move_x") - ahead * input.value("move_z")
	if state.over then
		way = vector.zero
	elseif vector.magnitude(way) > 1 then
		way = vector.normalize(way)
	end
	local runs = input.down("run")
	local speed = vector.magnitude(way) * (if runs then settings.run else settings.sneak)
	entity.velocity = (if speed > 0 then vector.normalize(way) * speed else vector.zero)
		+ vector.create(0, entity.velocity.y, 0)
	if speed < 0.1 then
		entity:play_animation("idle", { loop = true, blend = 0.2 })
	else
		entity:look_at(entity.position + way)
		entity:play_animation("walk", { loop = true, speed = speed / 3, blend = 0.15 })
	end

	-- Every step of somebody who runs can be heard.
	state.steps += speed * dt
	if state.steps > 1.6 then
		state.steps = 0
		if runs then
			entity:make_noise(settings.loud)
		end
	end
	if input.pressed("fire") and not state.over then
		local pebble = world.spawn("pebble", entity.position + vector.create(0, 0.6, 0) + ahead * 0.7)
		pebble.velocity = (ahead + vector.create(0, 0.55, 0)) * settings.throw
	end

	local chest = world.find("Chest")
	if chest and vector.magnitude(chest.position - entity.position) < 1.6 then
		chest:destroy()
		entity:set("has_it", true)
	elseif entity:get("has_it") and entity.position.z > 21 and not state.over then
		finish()
		game.win("You have it, and nobody knows.")
	end
end

function on_event(name: string)
	if name == "caught" and not state.over then
		finish()
		game.lose("A watchman has caught you.")
	end
end

function frame_update(_dt: number)
	local text = if entity:get("has_it") then "Get out through the gate" else "Take the chest"
	ui.text("aim", text, { x = 0.03, y = 0.04, size = 0.035 })
end
