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

-- Turns a figure the way it walks and moves its legs at that speed.
function steer.show_walk(who: Entity, velocity: vector)
	local way = steer.flat(velocity)
	local speed = vector.magnitude(way)
	if speed < 0.1 then
		who:play_animation("idle", { loop = true, blend = 0.2 })
	else
		who:look_at(who.position + way)
		-- The clip was made for 3 metres per second.
		who:play_animation("walk", { loop = true, speed = speed / 3, blend = 0.15 })
	end
end

return steer
