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

local function visible_player(): Entity?
	local player = world.find("Player")
	if not player then
		return nil
	end
	local way = player.position - entity.position
	if vector.magnitude(way) > settings.sight then
		return nil
	end
	local hit = world.raycast(entity.position, way, settings.sight, entity)
	return if hit and hit.entity == player then player else nil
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
	if other:has_tag("player") then
		world.broadcast("lost", "A guard caught you.")
	end
end

function on_event(name: string)
	if name == "game_over" then
		state.over = true
		entity.velocity = vector.zero
		steer.show_walk(entity, vector.zero)
	end
end
