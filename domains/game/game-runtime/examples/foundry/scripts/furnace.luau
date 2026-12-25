-- What can be seen and heard of the furnace's state.
local mates = require("./lib/mates")
local shown = { heat = -1, smokes = {}, fires = {}, hum = nil, look = 0 }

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
	-- Fire in five steps: effects cannot be changed while they go on.
	local step = math.ceil(heat / 25)
	if step ~= shown.heat then
		shown.heat = step
		clear(shown.fires)
		for _, side in { 1, -1 } do
			if step > 0 then
				table.insert(shown.fires, effects.play("mouth_fire", { on = entity, at = vector.create(0, 0.72, side * 2.55), amount = 0.3 + 0.22 * step, size = 0.6 + 0.12 * step }))
			end
		end
		if step > 0 then
			table.insert(shown.fires, effects.play("throat_fire", { on = entity, at = vector.create(0, 8.4, 0), amount = 0.2 + 0.22 * step, size = 0.55 + 0.13 * step }))
		end
	end
	local worry = if share < 0.25 then 2 elseif share < 0.5 then 1 else 0
	if worry ~= #shown.smokes then
		clear(shown.smokes)
		for index = 1, worry do
			table.insert(shown.smokes, effects.play("alarm_smoke", { on = entity, at = vector.create(0, 2 + index, 0) }))
		end
	end
end
