--!strict
-- Plays how it ends, and passes the marks of the cutscene on to the other scripts.
local ROLES = {
	comes = { "Ferry", "Ramp", "Passenger", "Walker", "Keeper", "Shore Camera", "Jetty Camera", "Greeting Camera", "Rim Light" },
	passes = { "Ferry", "Shore Camera" },
}

local function play(what: string)
	local roles: { [string]: Entity } = {}
	for _, name in ROLES[what] do
		local one = world.find(name)
		if one then
			roles[name] = one
		end
	end
	entity:play_sequence({ sequence = what, roles = roles })
end

function on_event(name: string)
	if name == "ferry_comes" then
		play("comes")
	elseif name == "ferry_passes" then
		play("passes")
	elseif name == "it is night" then
		world.broadcast("night")
	elseif name == "it has landed" then
		world.broadcast("landed")
	elseif name == "it has passed" then
		world.broadcast("passed")
	end
end

function control()
	-- Whoever has seen it goes on to the last seconds.
	local now = entity.sequence_time
	local evening = world.find("Evening")
	local last = if evening and evening:get("phase") == "comes" then 22.6 else 7
	if now and now > 1.8 and now < last and input.pressed("use") then
		entity.sequence_time = last
	end
end
