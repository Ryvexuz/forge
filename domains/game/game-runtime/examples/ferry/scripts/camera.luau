--!strict
-- Stands behind the walker, and nearer where something is in the way.
local settings = parameters({ far = 3.4, height = 1.62, side = 0.42 })
local at = vector.zero

function frame_update(dt: number)
	local who = world.find("Walker")
	if not who then
		return
	end
	local yaw, pitch = who:get("yaw") or 0, who:get("pitch") or -0.12
	local ahead = vector.create(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch))
	local right = vector.create(math.cos(yaw), 0, -math.sin(yaw))
	local pivot = who.position + vector.create(0, settings.height, 0) + right * settings.side
	local hit = world.raycast(pivot, -ahead, settings.far + 0.3, who)
	local far = if hit then math.max(0.6, hit.distance - 0.3) else settings.far
	local wanted = pivot - ahead * far
	-- It follows softly up and down, so that steps and planks do not shake it.
	at = if vector.magnitude(at - wanted) > 3 then wanted else vector.create(wanted.x, at.y + (wanted.y - at.y) * math.min(1, dt * 14), wanted.z)
	entity.position = at
	entity:look_at(at + ahead * 10)
end
