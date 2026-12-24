--!strict
local settings = parameters({ turns_per_second = 0.5 })

function frame_update(dt: number)
	entity.rotation += vector.create(0, settings.turns_per_second * 360 * dt, 0)
end

function on_trigger_enter(other: Entity)
	if other:has_tag("player") then
		other:send("key")
		audio.play("pickup", { at = entity.position })
		entity:destroy()
	end
end
