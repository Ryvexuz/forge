-- What can be seen and heard of the furnace's state.
local mates = require("./lib/mates")
local shown = { smokes = {}, fires = {}, hum = nil, look = 0 }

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

-- The flames and their light go with the heat, from 0 to 1.
local function fire(heat)
	if #shown.fires == 0 then
		for _, side in { 1, -1 } do
			table.insert(shown.fires, effects.play("mouth_fire", { on = entity, at = vector.create(0, 0.72, side * 2.55) }))
		end
		table.insert(shown.fires, effects.play("throat_fire", { on = entity, at = vector.create(0, 8.4, 0) }))
	end
	for index, one in shown.fires do
		local mouth = index < 3
		effects.change(one, {
			amount = if heat <= 0 then 0 elseif mouth then 0.3 + 0.9 * heat else 0.2 + 0.9 * heat,
			size = if mouth then 0.6 + 0.5 * heat else 0.55 + 0.52 * heat,
		})
	end
	for _, light in world.find_all("fire_light") do
		light:set_light({ on = heat > 0, intensity = 3 + 14 * heat, range = 5 + 5 * heat })
	end
end

function frame_update(dt)
	shown.look -= dt
	local rules = mates.rules()
	if shown.look > 0 then
		return
	end
	shown.look = 0.4
	-- The menu has no rules, but a fire.
	local heat = rules and rules:get("heat") or 70
	local share = if rules then (rules:get("iron") or 100) / (rules:get("iron_most") or 100) else 1
	audio.set_param("heat", heat / 100)
	fire(heat / 100)
	local worry = if share < 0.25 then 2 elseif share < 0.5 then 1 else 0
	if worry ~= #shown.smokes then
		clear(shown.smokes)
		for index = 1, worry do
			table.insert(shown.smokes, effects.play("alarm_smoke", { on = entity, at = vector.create(0, 2 + index, 0) }))
		end
	end
end
