--!strict
function on_trigger_enter(other: Entity)
	if other:has_tag("player") then
		world.broadcast("reached_exit")
	end
end
