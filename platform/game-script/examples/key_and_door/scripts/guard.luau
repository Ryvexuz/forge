--!strict
-- Walks between its post and a second point. Chases a player it can see.
local steer = require("./lib/steer")

local settings = parameters({
	patrol = vector.create(4, 0, 0),
	walk = 2,
	run = 3,
	sight = 5,
})
local state = persist({ post = vector.zero, returning = false, chasing = false, over = false })

function start()
	state.post = entity.position
end

-- The nearest one that somebody plays and that nothing hides.
local function visible_player(): Entity?
	local found: Entity? = nil
	local nearest = settings.sight
	for _, player in world.find_all("player") do
		local way = player.position - entity.position
		local distance = vector.magnitude(way)
		if net.owner(player) and distance <= nearest then
			local hit = world.raycast(entity.position, way, settings.sight, entity)
			if hit and hit.entity == player then
				found, nearest = player, distance
			end
		end
	end
	return found
end

function fixed_update(_dt: number)
	if state.over then
		return
	end
	local player = visible_player()
	if player then
		if not state.chasing then
			audio.play("alarm", { at = entity.position })
		end
		entity.velocity = steer.towards(entity.position, player.position, settings.run) or vector.zero
	else
		local goal = if state.returning then state.post else state.post + settings.patrol
		local velocity = steer.towards(entity.position, goal, settings.walk)
		if not velocity then
			state.returning = not state.returning
		end
		entity.velocity = velocity or vector.zero
	end
	steer.show_walk(entity, entity.velocity)
	state.chasing = player ~= nil
end

function on_collision(other: Entity)
	if other:has_tag("player") and net.owner(other) then
		world.broadcast("lost", text.get("lost.caught"))
	end
end

function on_event(name: string)
	if name == "game_over" then
		state.over = true
		entity.velocity = vector.zero
		steer.show_walk(entity, vector.zero)
	end
end
