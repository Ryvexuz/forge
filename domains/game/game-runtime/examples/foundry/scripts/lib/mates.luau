-- What several scripts ask for.
local mates = {}

function mates.flat(v)
	return vector.create(v.x, 0, v.z)
end

function mates.unit(v)
	local length = vector.magnitude(v)
	return if length > 0.0001 then v / length else vector.create(0, 0, -1)
end

-- Directions of somebody who looks that way, in degrees.
function mates.ways(yaw, pitch)
	local a, b = math.rad(yaw), math.rad(pitch)
	local ahead = vector.create(-math.sin(a) * math.cos(b), math.sin(b), -math.cos(a) * math.cos(b))
	return ahead, vector.create(math.cos(a), 0, -math.sin(a))
end

-- The yaw that looks along a direction.
function mates.yaw(way)
	return math.deg(math.atan2(-way.x, -way.z))
end

-- The shortest way from one angle to another.
function mates.turn(from, to)
	return (to - from + 180) % 360 - 180
end

local rules = nil
function mates.rules()
	if not rules or not rules.valid then
		rules = world.find("Rules")
	end
	return rules
end

-- Whether the shift is over and nothing should go on, although the picture still moves.
function mates.halted()
	local r = mates.rules()
	return r and r:get("phase") == "over" or false
end

-- The nearest with this tag for which `fits` holds, and how far it is.
function mates.nearest(tag, from, reach, fits)
	local found, best = nil, reach
	for _, one in world.find_all(tag) do
		local far = vector.magnitude(mates.flat(one.position - from))
		if far < best and (not fits or fits(one)) then
			found, best = one, far
		end
	end
	return found, best
end

function mates.standing(worker)
	return not worker:get("down")
end

-- Those that still go on. What lies there and is about to burst keeps its tag.
function mates.machines()
	local out = {}
	for _, machine in world.find_all("machine") do
		if (machine:get("hp") or 1) > 0 then
			table.insert(out, machine)
		end
	end
	return out
end

-- Harm to all people and machines around a point.
function mates.splash(at, reach, people, machines, by)
	for _, worker in world.find_all("worker") do
		local far = vector.magnitude(worker.position + vector.create(0, 0.9, 0) - at)
		if far < reach then
			worker:send("hurt", { amount = people * (1 - 0.6 * far / reach), from = at })
		end
	end
	if machines > 0 then
		for _, machine in mates.machines() do
			local far = vector.magnitude(machine.position + vector.create(0, 0.9, 0) - at)
			if far < reach then
				machine:send("hit", { amount = machines * (1 - 0.6 * far / reach), at = machine.position, by = by, blast = true })
			end
		end
	end
end

return mates
