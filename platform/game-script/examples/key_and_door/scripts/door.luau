--!strict
local settings = parameters({ keys = 1, rise = 3, seconds = 1.5 })
local state = persist({ open = false })

local function open()
	state.open = true
	audio.play("door_open", { at = entity.position, volume = 0.8 })
	local closed = entity.position
	local started = world.time()
	repeat
		task.wait()
		local part = math.min((world.time() - started) / settings.seconds, 1)
		entity.position = closed + vector.create(0, settings.rise * part, 0)
	until part == 1
end

function on_collision(other: Entity)
	if state.open or not other:has_tag("player") then
		return
	end
	if other:get("keys") >= settings.keys then
		task.spawn(open)
	else
		ui.text("hint", "The door is locked. Find the key.", { x = 0.35, y = 0.8 })
		task.delay(2, ui.clear, "hint")
	end
end
