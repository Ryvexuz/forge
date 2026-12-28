--!strict
-- The ferry waits far out with its lights on. How it comes in or goes by is in `cutscenes/`.
local state = persist({ hum = 0, time = 0 })

function start()
	local warm = vector.create(1, 0.72, 0.4)
	entity:set_glow(warm * 7, { material = "light" })
	entity:set_glow(warm * 1.2, { material = "dial" })
	entity:set_glow(vector.create(5, 0.25, 0.12), { material = "port" })
	entity:set_glow(vector.create(0.12, 4, 1.4), { material = "starboard" })
end

function on_event(name: string)
	if name == "ferry_comes" or name == "ferry_passes" then
		state.hum = audio.play("engine", { on = entity, loop = true, volume = 1 })
	elseif name == "landed" or name == "passed" then
		audio.stop(state.hum, 2)
	end
end
