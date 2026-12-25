-- A gap between two columns. A wall of brick or a barricade can stand in it, break and be built again.
local mates = require("./lib/mates")
local settings = parameters({ prefab = "brick_wall", filled = true })
replicate({ standing = "all", brick = "all" })
local state = persist({ wall = nil, look = 0, saws = 0 })

local function build()
	if state.wall and state.wall.valid then
		state.wall:destroy()
	end
	state.wall = world.spawn(settings.prefab, entity.position, { rotation = entity.rotation })
	state.saws = 0
	entity:set("standing", true)
end

function start()
	entity:set("brick", settings.prefab == "brick_wall")
	entity:set("standing", false)
	if settings.filled then
		build()
	end
end

-- `from` is where the blow came from.
local function fall(from)
	entity:set("standing", false)
	if state.wall and state.wall.valid then
		state.wall:shatter()
	end
	-- Loose bricks stay on each other until something pushes them.
	local out = entity.forward
	if from and vector.dot(out, from - entity.position) < 0 then
		out = -out
	end
	for index, height in { 0.5, 1.5 } do
		task.delay(0.02 * index, function()
			world.blast(entity.position + out * 0.9 + vector.create(0, height, 0), 2.6, 900, 5)
		end)
	end
	audio.play("wall_falls", { at = entity.position })
	effects.play("brick_dust", { at = entity.position + vector.create(0, 1, 0), size = 1.6, amount = 1.5 })
end

function fixed_update(dt)
	state.look -= dt
	if state.look > 0 or not entity:get("standing") then
		return
	end
	state.look = 0.2
	-- Holes as large as a door bring down the rest.
	if (state.wall.broken or 0) > 0.16 then
		fall()
	end
end

function on_event(name, data)
	if name == "build" then
		build()
		effects.play("done", { at = entity.position })
		audio.play("built", { at = entity.position })
	elseif entity:get("standing") then
		if name == "ram" then
			fall(data)
		elseif name == "saw" then
			state.saws += 1
			local out = mates.unit(mates.flat(data - entity.position))
			state.wall:strike(260, entity.position + out * 0.2 + vector.create(math.random() - 0.5, 0.6, 0), 0.5)
			effects.play("brick_dust", { at = entity.position + out * 0.3 + vector.create(0, 0.6, 0), size = 0.5, amount = 0.5 })
			if state.saws >= 7 then
				fall(data)
			end
		end
	end
end
