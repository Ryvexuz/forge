--!strict
-- Looks over the shoulder of the thief.
local settings = parameters({ far = 5.5, height = 0.8 })

function frame_update(_dt: number)
	local thief = world.find("Thief")
	if not thief then
		return
	end
	local yaw, pitch = thief:get("yaw") or 0, thief:get("pitch") or -0.35
	local ahead = vector.create(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch))
	local pivot = thief.position + vector.create(0, settings.height, 0)
	local hit = world.raycast(pivot, -ahead, settings.far + 0.3, thief)
	local far = if hit then math.max(0.8, hit.distance - 0.3) else settings.far
	entity.position = pivot - ahead * far
	entity:look_at(entity.position + ahead * 10)
end
