--!strict
-- The one who has to light the lamps. The camera reads `yaw` and `pitch`.
local settings = parameters({ walk = 1.7, run = 3.3, reach = 2.3 })
local state = persist({ way = 0, busy = 0 })

function start()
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
	if state.busy > 0 then
		way = vector.zero
	end
	local speed = vector.magnitude(way) * (if input.down("run") then settings.run else settings.walk)
	entity.velocity = (if speed > 0 then vector.normalize(way) * speed else vector.zero)
		+ vector.create(0, entity.velocity.y, 0)
	entity:animate("speed", speed)
	if speed > 0.1 then
		entity:look_at(entity.position + way)
	end
	if input.pressed("use") and state.busy <= 0 then
		local flame = lamp()
		if flame then
			state.busy = 0.7
			local there = flame.position
			entity:look_at(vector.create(there.x, entity.position.y, there.z))
			flame:send("light")
		end
	end
end

function fixed_update(dt: number)
	state.busy = math.max(0, state.busy - dt)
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

function frame_update(_dt: number)
	local ending = world.find("Ending")
	local busy = ui.is_open("title") or ui.is_open("end") or (ending and ending.sequence_time)
	local control = input.controls("use")[1]
	if busy or not control or not lamp() then
		ui.close("use")
		return
	end
	-- Below, where it covers neither the lamp nor the way.
	ui.show("use", ui.column {
		through = true, align = "center", justify = "end", padding = { 0, 60 },
		ui.row {
			background = "#141a1eb8", radius = 6, padding = { 18, 11 }, gap = 14, align = "center",
			ui.column {
				background = "#ffc56a", radius = 4, padding = { 11, 3 },
				ui.label { control.label, text_size = 22, weight = 700, color = "#1b1510" },
			},
			ui.label { "Light the lamp", text_size = 24, weight = 600, color = "#fff3dc" },
		},
	})
end
