--!strict
-- Can be heard where it falls, once.
local settings = parameters({ loud = 14 })
local state = persist({ fell = false })

function on_collision()
	if not state.fell then
		state.fell = true
		world.noise(entity.position, settings.loud)
		task.delay(6, function()
			entity:destroy()
		end)
	end
end
