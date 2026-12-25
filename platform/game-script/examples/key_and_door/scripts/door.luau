--!strict
-- Opens when the players have enough keys together.
local settings = parameters({ keys = 1, rise = 3, seconds = 1.5 })
local state = persist({ open = false })

calls({
	hint = {
		to = "player",
		run = function()
			ui.text("hint", "The door is locked. Find the key.", { x = 0.35, y = 0.8 })
			task.delay(2, ui.clear, "hint")
		end,
	},
})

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
	local keys = 0
	for _, player in world.find_all("player") do
		keys += player:get("keys") or 0
	end
	local owner = net.owner(other)
	if keys >= settings.keys then
		task.spawn(open)
	elseif owner then
		entity:call("hint", owner)
	end
end
