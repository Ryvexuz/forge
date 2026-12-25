--!strict
-- Follows whoever plays at this computer.
local settings = parameters({ offset = vector.create(0, 9, 7) })

function frame_update(_dt: number)
	for _, player in world.find_all("player") do
		if net.is_mine(player) then
			entity.position = player.position + settings.offset
			entity:look_at(player.position)
			return
		end
	end
end
