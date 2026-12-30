-- A base for a steam gun, empty at first. Whoever builds on it again makes the gun stronger.
local plan = require("./lib/plan")
local settings = parameters({ ready = false })
replicate({ level = "all" }) -- 0 without a gun

local function build()
	if entity:get("level") == 0 then
		world.spawn("steam_gun", entity.position, { rotation = entity.rotation })
	end
	entity:set("level", entity:get("level") + 1)
end

function start()
	entity:set("level", 0)
	if settings.ready then
		build()
	end
end

function on_event(name)
	if name == "build" and entity:get("level") < #plan.gun_costs then
		build()
		effects.play("done", { at = entity.position })
		audio.play("built", { at = entity.position })
	end
end
