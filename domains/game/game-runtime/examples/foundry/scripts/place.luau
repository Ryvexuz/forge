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

local function fall()
	entity:set("standing", false)
	if state.wall and state.wall.valid then
		state.wall:shatter()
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
	-- A wall with large holes does not stay up.
	if (state.wall.broken or 0) > 0.34 then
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
			world.blast(data, 1.5, 2600, 6)
			fall()
		elseif name == "saw" then
			state.saws += 1
			local out = mates.unit(mates.flat(data - entity.position))
			state.wall:strike(260, entity.position + out * 0.2 + vector.create(math.random() - 0.5, 0.6, 0), 0.5)
			effects.play("brick_dust", { at = entity.position + out * 0.3 + vector.create(0, 0.6, 0), size = 0.5, amount = 0.5 })
			if state.saws >= 7 then
				fall()
			end
		end
	end
end
