-- Holds a little scrap. Rivets, machines and blasts open it.
local settings = parameters({ worth = 6 })
local state = persist({ open = false })

function on_break(event)
	if not state.open and event.share > 0.12 then
		state.open = true
		entity:shatter()
		-- Loose boards stay on each other until something pushes them.
		task.delay(0.02, function()
			world.blast(entity.position + vector.create(0, 0.3, 0), 1.4, 200, 5)
		end)
		world.spawn("scrap", entity.position + vector.create(0, 0.2, 0), { properties = { worth = settings.worth } })
	end
end
