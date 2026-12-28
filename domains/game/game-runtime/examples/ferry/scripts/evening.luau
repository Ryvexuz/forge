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

-- What the evening does to a picture, by how far it is: gold, red, violet and blue.
local COLORS = {
	{ at = 0, warmth = 0.06, tint = 0, saturation = 1.02, dark = vector.create(1, 1, 1), bright = vector.create(1, 1, 1) },
	{ at = 0.35, warmth = 0.16, tint = 0.02, saturation = 1.06, dark = vector.create(1, 0.97, 1.02), bright = vector.create(1.04, 0.99, 0.94) },
	{ at = 0.58, warmth = 0.12, tint = 0.09, saturation = 1.08, dark = vector.create(1.02, 0.92, 1.12), bright = vector.create(1.05, 0.95, 0.98) },
	{ at = 0.72, warmth = -0.02, tint = 0.09, saturation = 1.04, dark = vector.create(0.98, 0.92, 1.2), bright = vector.create(1, 0.96, 1.05) },
	{ at = 0.86, warmth = -0.16, tint = 0.01, saturation = 1, dark = vector.create(0.9, 0.96, 1.2), bright = vector.create(0.97, 0.98, 1.05) },
	{ at = 1, warmth = -0.2, tint = 0.01, saturation = 0.94, dark = vector.create(0.86, 0.96, 1.26), bright = vector.create(0.97, 0.99, 1.06) },
}
local function colors(far: number, exposure: number)
	local i = 1
	while i < #COLORS - 1 and far > COLORS[i + 1].at do
		i += 1
	end
	local from, to = COLORS[i], COLORS[i + 1]
	local t = math.clamp((far - from.at) / (to.at - from.at), 0, 1)
	world.picture({
		exposure = exposure,
		warmth = math.lerp(from.warmth, to.warmth, t), tint = math.lerp(from.tint, to.tint, t), saturation = math.lerp(from.saturation, to.saturation, t),
		dark = vector.lerp(from.dark, to.dark, t), bright = vector.lerp(from.bright, to.bright, t),
	})
end

local function light()
	local far = entity:get("gone") or 0
	-- What burns gets stronger from the first minute to the last.
	local dusk = math.clamp((far - 0.12) / 0.75, 0, 1)
	if entity:get("moon") then
		-- The same light, high over the lake and weak: the moon.
		dusk = 1
		world.daylight({
			from = up_there(33, -48), strength = 0.1, color = vector.create(0.72, 0.85, 1),
			sky = 1.1, clouds = 0.2, stars = 1,
		})
		world.picture({ exposure = 1.35 })
	else
		-- It goes north while it sinks, as in the summer, by the same angle in each second. When 45 seconds are
		-- left it is at the edge of the lake, and all that is light after that is the sky.
		local high = 8.6 - 13.8 * far
		-- Eyes get used to the dark, so the last blue light counts for more and more.
		local deep = math.max(0, -high - 1.6)
		world.daylight({
			from = up_there(high, 84 - 24 * far), sky = (0.6 + 0.5 * dusk) * 2 ^ (0.6 * deep), clouds = 0.2,
			stars = math.clamp((far - 0.72) / 0.28, 0, 1),
		})
		colors(far, 2 ^ (0.45 * deep))
	end
	-- Whoever lives here has a light on, and the windows show it more and more.
	for _, lamp in world.find_all("house_light") do
		lamp:set_light({ on = true, intensity = 4 + 6 * dusk })
	end
	for _, porch in world.find_all("porch_light") do
		porch:set_light({ on = true, intensity = 0.6 + 10 * dusk ^ 1.6 })
	end
	for _, house in world.find_all("home") do
		house:set_glow(vector.create(1, 0.62, 0.28) * (2 + 12 * dusk), { material = "lamp" })
	end
	if dusk > 0.3 and not state.crickets then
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
