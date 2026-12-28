--!strict
-- The evening: the sun goes down evenly, the lamps are counted, and then the ferry comes in or goes by.
local settings = parameters({ daylight = 120 })
local state = persist({ lit = 0, phase = "waits", crickets = false })
-- How far the evening is, 1 when the last light is gone, and whether the moon shines. Everybody in the
-- game gets both, and makes the light of them.
replicate({ gone = "all", moon = "all" })

-- The way to something in the sky that is `high` degrees up and `west` degrees to the left of north.
local function up_there(high: number, west: number): vector
	local h, w = math.rad(high), math.rad(west)
	return vector.create(-math.sin(w) * math.cos(h), math.sin(h), -math.cos(w) * math.cos(h))
end

local function light()
	local far = entity:get("gone") or 0
	local dusk = math.clamp((far - 0.4) / 0.6, 0, 1)
	if entity:get("moon") then
		-- The same light, high over the lake and weak: the moon.
		world.daylight({
			from = up_there(33, -48), strength = 0.1, color = vector.create(0.72, 0.85, 1),
			sky = 1.1, clouds = 0.2, stars = 1,
		})
	else
		-- It goes north while it sinks, as in the summer, and is behind the hills before the sky is dark. Far
		-- below them it would leave no light at all, so it stays there and gets weaker, evenly for the eye.
		world.daylight({
			from = up_there(9 - 7.2 * far, 84 - 24 * far),
			strength = 4.2 * 0.5 ^ (3.1 * dusk), color = vector.create(1 - 0.5 * dusk, 1 - 0.25 * dusk, 1 + 0.2 * dusk),
			sky = 0.6 + 0.45 * dusk, clouds = 0.2, stars = math.clamp((far - 0.8) / 0.2, 0, 1),
		})
	end
	-- Whoever lives here has a light on, and the windows show it more and more.
	for _, lamp in world.find_all("house_light") do
		lamp:set_light({ on = true, intensity = 5 + 4 * dusk })
	end
	for _, porch in world.find_all("porch_light") do
		porch:set_light({ on = dusk > 0, intensity = 9 * math.clamp(dusk * 2, 0, 1) })
	end
	if dusk > 0.1 and not state.crickets then
		state.crickets = true
		audio.play("crickets", { loop = true, volume = 0.22 })
	end
end

function start()
	entity:set("gone", 0)
	entity:set("lit", 0)
	audio.play("wind", { loop = true, volume = 0.3 })
	for _, house in world.find_all("home") do
		house:set_glow(vector.create(2.2, 1.5, 0.75), { material = "shade" })
	end
end

local function phase(now: string)
	state.phase = now
	entity:set("phase", now)
end

function on_event(name: string)
	if name == "begin" and state.phase == "waits" then
		phase("evening")
	elseif name == "lamp_lit" then
		state.lit += 1
		entity:set("lit", state.lit)
		if state.lit == #world.find_all("flame") and state.phase == "evening" then
			phase("comes")
			audio.play("horn", { volume = 0.5 })
			-- The last flame has to grow first.
			task.delay(2.4, function()
				world.broadcast("ferry_comes")
			end)
		end
	elseif name == "night" then
		entity:set("moon", true)
	elseif name == "landed" and state.phase == "comes" then
		phase("over")
		audio.play("bell", { volume = 0.6 })
		world.broadcast("over", { won = true })
	elseif name == "passed" and state.phase == "passes" then
		phase("over")
		world.broadcast("over", { won = false })
	end
end

function fixed_update(dt: number)
	if state.phase ~= "evening" then
		return
	end
	local gone = (entity:get("gone") or 0) + dt / settings.daylight
	entity:set("gone", gone)
	entity:set("left", math.max(0, (1 - gone) * settings.daylight))
	if gone >= 1 then
		phase("passes")
		audio.play("horn", { volume = 0.35, pitch = 0.94 })
		world.broadcast("ferry_passes")
	end
end

function frame_update(_dt: number)
	light()
end
