--!strict
-- Looks from behind the car, the way that its driver looks.
local settings = parameters({ far = 7, height = 1.6 })

function frame_update(_dt: number)
	local car = world.find("Car")
	if not car then
		return
	end
	local yaw, pitch = car:get("yaw") or 0, car:get("pitch") or -0.08
	local ahead = vector.create(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch))
	local pivot = car.position + vector.create(0, settings.height, 0)
	local hit = world.raycast(pivot, -ahead, settings.far + 0.3, car)
	local far = if hit then math.max(1, hit.distance - 0.3) else settings.far
	local place = pivot - ahead * far
	entity.position = vector.create(place.x, math.max(0.3, place.y), place.z)
	entity:look_at(entity.position + ahead * 10)
end
