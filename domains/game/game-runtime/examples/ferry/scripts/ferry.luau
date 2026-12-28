--!strict
-- Waits far out. It comes to the jetty when it sees five lamps, and goes by when it does not.
local settings = parameters({ speed = 9 })
local state = persist({ way = "", hum = 0 })
local LANDING = vector.create(0, 0, -26.2)

local function set_off(path: string)
	local way = world.find(path)
	if way then
		state.way = path
		entity:ride(way, { speed = settings.speed, start = 0, at_end = "stop", turned = true })
		state.hum = audio.play("engine", { on = entity, loop = true, volume = 1 })
	end
end

function start()
	entity:set_glow(vector.create(9, 6.5, 3.4), { material = "lamp" })
	entity:set_glow(vector.create(1.1, 0.75, 0.35), { material = "glass" })
end

function on_event(name: string)
	if name == "ferry_comes" then
		set_off("Way In")
	elseif name == "ferry_passes" then
		set_off("Way By")
	elseif name == "path_end" then
		audio.stop(state.hum, 2)
		world.broadcast(if state.way == "Way In" then "landed" else "passed")
	end
end

function fixed_update(_dt: number)
	if state.way == "Way In" and entity.ride_speed then
		-- It gets slower where the jetty is near.
		local far = vector.magnitude(entity.position - LANDING)
		entity.ride_speed = math.clamp(far * 0.32, 0.5, settings.speed)
	end
end
