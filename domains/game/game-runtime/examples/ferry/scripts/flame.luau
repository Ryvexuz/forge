--!strict
-- The flame in a lamp. It is dark until somebody lights it.
local settings = parameters({ intensity = 19 })
local state = persist({ lit = false, burns = 0, time = 0 })
local WARM = vector.create(1, 0.6, 0.26)

-- A flame hardly shows in the sun, and is all the light there is at night.
local function strength(): number
	local evening = world.find("Evening")
	if not evening or evening:get("moon") then
		return 0.75
	end
	local far = evening:get("gone") or 0
	return 0.1 + 0.9 * math.clamp((far - 0.05) / 0.85, 0, 1) ^ 2
end

local function show()
	-- No two lamps flicker alike.
	local shake = 0.94 + 0.09 * math.noise(state.time * 2.6, entity.id * 7.3) + 0.05 * math.noise(state.time * 9, entity.id * 3.1)
	local bright = state.burns * shake * strength()
	entity:set_light({ on = state.lit, intensity = settings.intensity * bright })
	local lamp = entity.parent
	if lamp then
		lamp:set_glow(WARM * (2.5 * state.burns + 13 * bright), { material = "lamp" })
	end
end

function start()
	show()
end

function on_event(name: string)
	if name == "light" and not state.lit then
		state.lit = true
		entity:set("lit", true)
		audio.play("match", { at = entity.position })
		world.broadcast("lamp_lit")
		show()
	end
end

function fixed_update(dt: number)
	if state.lit then
		state.time += dt
		state.burns = math.min(1, state.burns + dt / 1.4)
		show()
	end
end
