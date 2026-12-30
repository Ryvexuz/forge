-- What can be seen and heard of the furnace's state.
local mates = require("./lib/mates")
local shown = { smokes = {}, fires = {}, hum = nil, look = 0, heat = nil, want = 0, surge = 0 }

-- Where flames are, and from which heat on. `cold` ones come when the fire is lower than that.
local FIRES = {
	{ name = "hearth_fire", at = vector.create(0, 0.95, 0), from = 0.02, small = 0.55 },
	{ name = "mouth_fire", at = vector.create(0, 0.62, 1.95), from = 0.12, small = 0.5 },
	{ name = "mouth_fire", at = vector.create(0, 0.62, -1.95), from = 0.12, small = 0.5 },
	{ name = "mouth_licks", at = vector.create(0, 1.5, 2.45), from = 0.6, small = 0.7 },
	{ name = "mouth_licks", at = vector.create(0, 1.5, -2.45), from = 0.6, small = 0.7 },
	{ name = "throat_fire", at = vector.create(0, 8.35, 0), from = 0.1, small = 0.5 },
	{ name = "smoulder", at = vector.create(0, 1.5, 2.3), cold = 0.3 },
	{ name = "smoulder", at = vector.create(0, 1.5, -2.3), cold = 0.3 },
	{ name = "smoulder", at = vector.create(0, 8.8, 0), cold = 0.3 },
}

function on_event(name, data)
	if name == "struck" then
		local way = mates.unit(mates.flat(data - entity.position))
		effects.play("strong_sparks", { at = entity.position + way * 3 + vector.create(0, 1.1, 0), direction = way + vector.create(0, 0.5, 0) })
		audio.play("furnace_hit", { at = entity.position + way * 3 + vector.create(0, 1, 0) })
	end
end

function client_start()
	shown.hum = audio.play("furnace", { at = entity.position + vector.create(0, 1.5, 0) })
end

local function clear(list)
	for _, one in list do
		effects.stop(one)
	end
	table.clear(list)
end

-- The flames go with the heat, from 0 to 1.
local function flames(heat)
	for index, fire in FIRES do
		if not shown.fires[index] then
			shown.fires[index] = effects.play(fire.name, { on = entity, at = fire.at })
		end
		local share
		if fire.cold then
			share = math.clamp((fire.cold - heat) / fire.cold, 0, 1)
			effects.change(shown.fires[index], { amount = share, size = 0.7 + 0.5 * share })
		else
			share = math.clamp((heat - fire.from) / (1 - fire.from), 0, 1)
			effects.change(shown.fires[index], {
				amount = if share <= 0 then 0 else 0.35 + 0.85 * share,
				size = fire.small + (1.1 - fire.small) * share + 0.25 * shown.surge,
			})
		end
	end
end

-- Coal, brick and light every frame, because fire never keeps still.
local function glow(heat, t)
	entity:set_material_value("heat", heat, { on = "coals" })
	entity:set_material_value("heat", heat, { on = "lining" })
	local flicker = 1 + 0.10 * math.sin(t * 11.3) + 0.08 * math.sin(t * 17.9 + 1.7) + 0.09 * math.sin(t * 5.1 + 0.6)
	local bright = (heat * heat * 0.6 + heat * 0.4) * flicker + 0.25 * shown.surge
	local red = vector.create(1, 0.10 + 0.24 * heat, 0.01 + 0.04 * heat)
	entity:set_glow(red * (6 * bright), { material = "slot" })
	local color = vector.create(1, 0.26 + 0.18 * heat, 0.05 + 0.08 * heat)
	for index, light in world.find_all("fire_light") do
		local own = 1 + 0.12 * math.sin(t * 13.7 + index * 2.1)
		light:set_light({ on = heat > 0.01, color = color, intensity = 3 + 42 * bright * own, range = 7 + 9 * heat })
	end
	for _, light in world.find_all("hearth_light") do
		light:set_light({ on = heat > 0.01, color = color, intensity = 0.6 + 7 * bright })
	end
end

function frame_update(dt)
	local rules = mates.rules()
	-- The menu has no rules, but a fire.
	local want = (rules and rules:get("heat") or 70) / 100
	if not shown.heat then
		shown.heat, shown.want = want, want
	end
	if want > shown.want + 0.08 then
		-- Fresh coal: it flares up.
		shown.surge = 1
	end
	shown.want = want
	shown.surge = math.max(0, shown.surge - dt / 1.6)
	shown.heat += (want - shown.heat) * (1 - math.exp(-dt * 2.5))
	glow(math.clamp(shown.heat + 0.2 * shown.surge, 0, 1), world.time())
	shown.look -= dt
	if shown.look > 0 then
		return
	end
	shown.look = 0.2
	local share = if rules then (rules:get("iron") or 100) / (rules:get("iron_most") or 100) else 1
	audio.set_param("heat", want)
	flames(shown.heat)
	local worry = if share < 0.25 then 2 elseif share < 0.5 then 1 else 0
	if worry ~= #shown.smokes then
		clear(shown.smokes)
		for index = 1, worry do
			table.insert(shown.smokes, effects.play("alarm_smoke", { on = entity, at = vector.create(0, 2 + index, 0) }))
		end
	end
end
