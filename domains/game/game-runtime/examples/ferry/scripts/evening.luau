--!strict
-- The evening: the light goes, the lamps are counted, and then the ferry comes in or goes by.
local settings = parameters({ daylight = 110 })
local state = persist({ time = 0, lit = 0, phase = "waits", told = 0, crickets = false })
local NIGHT = 1.15

-- How far the evening is: 0 at the start, 1 when the last light is gone.
local function gone(): number
	return state.time / settings.daylight
end

local function light(seconds: number)
	local far = math.min(gone(), NIGHT)
	-- It sinks fast at first and stays a little below the hills, where the sky is blue for long.
	local high = 0.3 - 0.37 * far
	local night = math.clamp((far - 0.7) / 0.3, 0, 1)
	world.daylight({
		from = vector.create(-0.62, high, -0.42),
		strength = 4.2 + 5 * night,
		sky = 0.42 + 0.7 * night,
		clouds = 0.24 + 0.1 * far,
		stars = 0.5 * night,
	}, seconds)
	-- The keeper has a light on when it gets dark.
	for _, house in world.find_all("home") do
		house:set_glow(vector.create(2.6, 1.45, 0.55) * math.clamp((far - 0.45) / 0.2, 0, 1), { material = "glass", seconds = seconds })
	end
	for _, porch in world.find_all("porch_light") do
		porch:set_light({ on = far > 0.5, intensity = 9 * math.clamp((far - 0.5) / 0.15, 0, 1) })
	end
	if far > 0.55 and not state.crickets then
		state.crickets = true
		audio.play("crickets", { loop = true, volume = 0.22 })
	end
end

function start()
	state.lit = 0
	light(0)
	audio.play("wind", { loop = true, volume = 0.3 })
end

function on_event(name: string)
	if name == "begin" and state.phase == "waits" then
		state.phase = "evening"
	elseif name == "lamp_lit" then
		state.lit += 1
		if state.lit == #world.find_all("flame") and state.phase == "evening" then
			state.phase = "comes"
			audio.play("horn", { volume = 0.5 })
			world.broadcast("ferry_comes")
		end
	elseif name == "landed" and state.phase == "comes" then
		state.phase = "over"
		audio.play("bell", { volume = 0.6 })
		world.broadcast("over", { won = true })
	elseif name == "passed" and state.phase == "passes" then
		state.phase = "over"
		world.broadcast("over", { won = false })
	end
	entity:set("lit", state.lit)
	entity:set("phase", state.phase)
end

function fixed_update(dt: number)
	if state.phase == "waits" or state.phase == "over" then
		return
	end
	-- Once the ferry is on its way the night only has to fall.
	state.time += dt
	state.told -= dt
	if state.told <= 0 then
		state.told = 0.5
		light(0.5)
	end
	if state.phase == "evening" and gone() >= 1 then
		state.phase = "passes"
		entity:set("phase", state.phase)
		audio.play("horn", { volume = 0.35, pitch = 0.94 })
		world.broadcast("ferry_passes")
	end
	entity:set("left", math.max(0, settings.daylight - state.time))
end
