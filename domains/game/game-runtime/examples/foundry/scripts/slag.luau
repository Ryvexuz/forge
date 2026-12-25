-- A lump of liquid iron in the air.
local mates = require("./lib/mates")
local state = persist({ age = 0, way = nil })

function start()
	state.way = entity:get("way") or vector.zero
	effects.play("slag_trail", { on = entity })
end

local function burst(at)
	effects.play("slag_splash", { at = at })
	audio.play("splash", { at = at })
	mates.splash(at, 2.3, entity:get("bite") or 15, 0)
	world.blast(at, 1.2, 260, 3)
	local furnace = world.find("Furnace")
	if vector.magnitude(mates.flat(furnace.position - at)) < 4.4 then
		mates.rules():send("burn", entity:get("burn") or 3)
		furnace:send("struck", at)
	end
	entity:destroy()
end

function fixed_update(dt)
	if mates.halted() then
		return
	end
	state.age += dt
	local step = state.way * dt
	local hit = if state.age > 0.12 then world.raycast(entity.position, step, vector.magnitude(step) + 0.2, entity) else nil
	if hit and not hit.entity:has_tag("machine") then
		burst(hit.point)
	elseif entity.position.y < 0.05 or state.age > 6 then
		burst(entity.position)
	else
		entity.position += step
		state.way += vector.create(0, -9.81 * dt, 0)
	end
end
