--!strict
local steer = require("./lib/steer")

local settings = parameters({ speed = 4 })
replicate({ keys = "all", frozen = "owner" })

function start()
	entity:set("keys", 0)
end

function control(_dt: number)
	local way = vector.zero
	if not entity:get("frozen") then
		way = vector.create(input.value("move_x"), 0, input.value("move_z"))
		if vector.magnitude(way) > 1 then
			way = vector.normalize(way)
		end
	end
	-- Falling stays with physics.
	entity.velocity = way * settings.speed + vector.create(0, entity.velocity.y, 0)
	steer.show_walk(entity, way * settings.speed)
end

function on_event(name: string)
	if name == "key" then
		entity:set("keys", entity:get("keys") + 1)
	elseif name == "game_over" then
		entity:set("frozen", true)
	end
end
