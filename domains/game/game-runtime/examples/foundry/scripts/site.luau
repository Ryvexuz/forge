-- A base for a steam gun, empty at first.
local settings = parameters({ ready = false })
replicate({ ready = "all" })

local function build()
	entity:set("ready", true)
	world.spawn("steam_gun", entity.position, { rotation = entity.rotation })
end

function start()
	entity:set("ready", false)
	if settings.ready then
		build()
	end
end

function on_event(name)
	if name == "build" and not entity:get("ready") then
		build()
		effects.play("done", { at = entity.position })
		audio.play("built", { at = entity.position })
	end
end
