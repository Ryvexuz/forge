--!strict
-- The one who has to light the lamps. The camera reads `yaw` and `pitch`.
local settings = parameters({ walk = 1.7, run = 3.3, reach = 2.6 })
-- `lighting` is how long the lamp at `lamp` is being lit, or nil.
local state = persist({ way = 0, lighting = nil :: number?, lamp = 0, steps = 0 })
local HAND = "Bip01 R Hand"

-- The stick with its flame is only there while a lamp is being lit.
local function show_stick(shown: boolean)
	local stick = world.find("Lighter")
	local fire = world.find("Small Flame")
	if stick and fire then
		stick.visible = shown
		fire:set_effect({ on = shown })
		fire:set_light({ on = shown })
	end
end

function start()
	show_stick(false)
	entity:set("yaw", math.rad(entity.rotation.y))
end

-- The nearest lamp that is still dark and near enough.
local function lamp(): Entity?
	local best, near = nil, settings.reach
	for _, flame in world.find_all("flame") do
		local away = flame.position - entity.position
		local far = vector.magnitude(vector.create(away.x, 0, away.z))
		if not flame:get("lit") and far < near then
			best, near = flame, far
		end
	end
	return best
end

-- The flame of the lamp that is being lit.
local function chosen(): Entity?
	for _, flame in world.find_all("flame") do
		if flame.id == state.lamp then
			return flame
		end
	end
	return nil
end

local function flat(way: vector): vector
	return vector.create(way.x, 0, way.z)
end

-- The way to where the lamp is in reach of an arm, and how fast to go.
local function to_lamp(): (vector, number)
	local flame = chosen()
	if not flame then
		return vector.zero, 0
	end
	local away = flat(flame.position - entity.position)
	local far = vector.magnitude(away) - 0.6
	return away, if math.abs(far) < 0.06 then 0 else math.clamp(far * 5, -0.7, 1.5)
end

function control(dt: number)
	local yaw = (entity:get("yaw") or 0) - input.value("look_x") * 0.2 - input.value("turn_x") * dt * 2.4
	local pitch = (entity:get("pitch") or -0.12) - input.value("look_y") * 0.2 - input.value("turn_y") * dt * 1.6
	entity:set("yaw", yaw)
	entity:set("pitch", math.clamp(pitch, -1.1, 0.45))
	local ahead = vector.create(-math.sin(yaw), 0, -math.cos(yaw))
	local right = vector.create(-ahead.z, 0, ahead.x)
	local way = right * input.value("move_x") - ahead * input.value("move_z")
	if vector.magnitude(way) > 1 then
		way = vector.normalize(way)
	end
	local speed = vector.magnitude(way) * (if input.down("run") then settings.run else settings.walk)
	if state.lighting then
		-- Two steps to the lamp, and then stand.
		way, speed = to_lamp()
	end
	entity.velocity = (if speed > 0 then vector.normalize(way) * speed else vector.zero)
		+ vector.create(0, entity.velocity.y, 0)
	entity:animate("speed", speed)
	if speed > 0.1 then
		entity:look_at(entity.position + way)
	end
	if input.pressed("use") and not state.lighting then
		local flame = lamp()
		if flame then
			state.lighting, state.lamp, state.steps = 0, flame.id, 0
		end
	end
end

-- The arm goes up with the burning stick, the lamp catches fire, and the arm comes down.
local function light(dt: number)
	local flame, stick = chosen(), world.find("Lighter")
	local since = state.lighting
	if not since or not flame or not stick then
		return
	end
	local _, speed = to_lamp()
	state.steps += dt
	-- Something may stand in the way, such as a bench. An arm is long enough for that.
	if since == 0 and speed > 0 and state.steps < 1.2 then
		return
	end
	if since == 0 then
		audio.play("match", { at = entity.position })
		local out = flat(entity.position - flame.position)
		local side = vector.create(-out.z, 0, out.x)
		entity:look_at(vector.create(flame.position.x, entity.position.y, flame.position.z))
		entity:reach(HAND, flame.position + vector.normalize(out) * 0.34 + side * -0.05 + vector.create(0, -0.3, 0), { seconds = 0.45 })
		entity:aim({ "Bip01 Neck", "Bip01 Head" }, flame.position + vector.create(0, 0.2, 0), { limit = 50, seconds = 0.4 })
	end
	local now = since + dt
	if since < 0.75 and now >= 0.75 then
		flame:send("light")
	elseif since < 1.35 and now >= 1.35 then
		entity:reach(HAND, nil, { seconds = 0.5 })
		entity:aim("Bip01 Head", nil, { seconds = 0.6 })
	end
	state.lighting = if now > 1.75 then nil else now
	local shown = now > 0.06 and now < 1.6
	if stick.visible ~= shown then
		show_stick(shown)
	end
end

function fixed_update(dt: number)
	light(dt)
	-- Steps sound like what is below them.
	local velocity = entity.velocity
	local speed = math.sqrt(velocity.x ^ 2 + velocity.z ^ 2)
	state.way += speed * dt
	if state.way > (if speed > 2.4 then 1.05 else 0.72) then
		state.way = 0
		local below = world.raycast(entity.position + vector.create(0, 0.4, 0), vector.create(0, -1, 0), 1.2, entity)
		local step = below and below.material and below.material.step
		if step and below then
			audio.play(step, { at = below.point, volume = if speed > 2.4 then 0.5 else 0.3 })
		end
	end
end

-- The stick is in the hand, and its end at the flame.
local function hold_stick()
	local stick, flame = world.find("Lighter"), chosen()
	if stick and stick.visible and flame then
		local hand = entity:joint_place(HAND)
		local out = vector.normalize(flat(hand - flame.position))
		stick:look_at(flame.position + out * 0.12 - vector.create(0, 0.1, 0))
		stick.position = hand + vector.create(0, 0.07, 0)
	end
end

function frame_update(_dt: number)
	hold_stick()
	local ending = world.find("Ending")
	local busy = state.lighting or ui.is_open("title") or ui.is_open("end") or (ending and ending.sequence_time)
	local control = input.controls("use")[1]
	local flame = lamp()
	if busy or not control or not flame then
		ui.close("use")
		return
	end
	-- Beside the lamp, below its flame.
	ui.show("use", ui.row {
		through = true, background = "#141a1ed9", radius = 6, padding = { 14, 9 }, gap = 12, align = "center",
		ui.column {
			background = "#ffc56a", radius = 4, padding = { 10, 2 },
			ui.label { control.label, text_size = 21, weight = 700, color = "#1b1510" },
		},
		ui.label { "Light the lamp", text_size = 22, weight = 600, color = "#fff3dc" },
	}, { on = flame, at = vector.create(0, -0.42, 0) })
end
