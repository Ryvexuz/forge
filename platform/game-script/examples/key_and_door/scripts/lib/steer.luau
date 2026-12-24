--!strict
-- Helpers for things that walk on the ground.
local steer = {}

function steer.flat(v: vector): vector
	return vector.create(v.x, 0, v.z)
end

-- Velocity that walks from one point towards another, or nil once it is there.
function steer.towards(from: vector, to: vector, speed: number): vector?
	local way = steer.flat(to - from)
	local distance = vector.magnitude(way)
	if distance < 0.1 then
		return nil
	end
	return way / distance * speed
end

return steer
