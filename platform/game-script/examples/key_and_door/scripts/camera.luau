--!strict
local settings = parameters({ target = entity, offset = vector.create(0, 9, 7) })

function frame_update(_dt: number)
	if settings.target.valid then
		entity.position = settings.target.position + settings.offset
		entity:look_at(settings.target.position)
	end
end
