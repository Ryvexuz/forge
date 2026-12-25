-- Flies to whoever comes near and is worth something.
local mates = require("./lib/mates")
local state = persist({ age = 0 })

function fixed_update(dt)
	state.age += dt
	if state.age > 40 then
		entity:destroy()
		return
	end
	local worker, far = mates.nearest("worker", entity.position, 4.5, mates.standing)
	if worker and state.age > 0.5 then
		local way = worker.position + vector.create(0, 0.9, 0) - entity.position
		if far < 0.9 then
			mates.rules():send("scrap", entity:get("worth") or 4)
			audio.play("scrap", { at = entity.position })
			effects.play("pick", { at = entity.position })
			entity:destroy()
			return
		end
		entity.position += mates.unit(way) * math.min(vector.magnitude(way), (11 - 2 * far) * dt)
	end
end

function frame_update(dt)
	entity.rotation += vector.create(0, 70 * dt, 0)
end
