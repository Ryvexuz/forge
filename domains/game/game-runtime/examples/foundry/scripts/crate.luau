-- Holds a little scrap. Rivets, machines and blasts open it.
local settings = parameters({ worth = 6 })
local state = persist({ open = false })

function on_break(event)
	if not state.open and event.share > 0.12 then
		state.open = true
		entity:shatter()
		world.spawn("scrap", entity.position + vector.create(0, 0.2, 0), { properties = { worth = settings.worth } })
	end
end
