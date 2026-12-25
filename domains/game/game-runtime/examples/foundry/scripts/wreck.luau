-- Part of a machine that is no more. Every computer has its own, so it moves by itself here.
local state = persist({ age = 0, way = nil, spin = nil, low = 0.1 })

function client_start()
	state.way = entity:get("way") or vector.zero
	state.spin = vector.create(math.random() - 0.5, math.random() - 0.5, math.random() - 0.5) * 900
end

function frame_update(dt)
	if not state.way then
		return
	end
	state.age += dt
	state.way += vector.create(0, -9.81 * dt, 0)
	local at = entity.position + state.way * dt
	if at.y < state.low and state.way.y < 0 then
		at = vector.create(at.x, state.low, at.z)
		state.way = vector.create(state.way.x * 0.6, -state.way.y * 0.35, state.way.z * 0.6)
		state.spin *= 0.5
		if math.abs(state.way.y) < 0.6 then
			state.way, state.spin = vector.create(state.way.x * 0.5, 0, state.way.z * 0.5), vector.zero
		end
	end
	-- At the end it sinks into the ground.
	if state.age > 7 then
		state.low -= dt * 0.4
	end
	entity.position = at
	entity.rotation += state.spin * dt
end

function start()
	task.delay(8.5, function()
		entity:destroy()
	end)
end
