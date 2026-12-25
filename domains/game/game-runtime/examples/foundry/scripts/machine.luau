-- The machines. All walk to the furnace, and each kind has its own way to be a nuisance:
-- a scrapper runs at whoever is near, a breaker makes new ways through the walls, a spitter stays
-- away and throws slag, and the colossus does what it likes.
local plan = require("./lib/plan")
local mates = require("./lib/mates")

local settings = parameters({ kind = "scrapper" })
replicate({ hp = "all", hp_most = "all", armoured = "all", middle = "all", winding = "all" })

local me = plan.machines[settings.kind]
local state = persist({
	mode = "go",
	since = 0,
	goal = nil,
	aim = nil,
	think = 0,
	ready_at = 0,
	done = false,
	bearing = 0,
	clip = "",
	stuck = 0,
	dead = false,
	halted = false,
	last = vector.zero,
})

local reach = { scrapper = 1.75, breaker = 3.6, spitter = 13, colossus = 3.4 }
local middle = { scrapper = 0.6, breaker = 1.2, spitter = 1.2, colossus = 3.0 }

local function show(clip, again)
	if state.clip ~= clip or again then
		state.clip = clip
		entity:play_animation(clip, { loop = clip == "walk" or clip == "idle", blend = 0.12 })
	end
end

local function furnace()
	return world.find("Furnace").position
end

local function face(point, dt, speed)
	local way = mates.flat(point - entity.position)
	if vector.magnitude(way) > 0.05 then
		local yaw = entity.rotation.y
		local turn = mates.turn(yaw, mates.yaw(way))
		entity.rotation = vector.create(0, yaw + math.clamp(turn, -speed * dt, speed * dt), 0)
		return math.abs(turn)
	end
	return 0
end

local function enter(mode)
	state.mode, state.since = mode, 0
end

local function walk(point)
	state.goal = point
	entity:walk_to(point, { arrive = 0.5 })
end

-- A place beside the furnace, on the side that this machine comes from.
local function beside_furnace(distance)
	local centre = furnace()
	local way = mates.flat(entity.position - centre)
	local yaw = math.rad(mates.yaw(way) + state.bearing)
	local out = vector.create(-math.sin(yaw), 0, -math.cos(yaw))
	return centre + out * distance
end

-- The wall that is worth breaking: near, and on the way.
local function wall_ahead()
	local centre, best, found = furnace(), math.huge, nil
	for _, place in world.find_all("place") do
		if place:get("standing") then
			local far = vector.magnitude(mates.flat(place.position - entity.position))
				+ 0.6 * vector.magnitude(mates.flat(place.position - centre))
				+ (if place:get("brick") then 0 else -4)
			if far < best then
				best, found = far, place
			end
		end
	end
	return found
end

-- The wall to break when no way leads to the furnace. It stays the same one until it falls:
-- the way to the wall is free, so "unreachable" is over as soon as this machine goes there.
local function wall_in_the_way(blocked)
	if state.wall and not (state.wall.valid and state.wall:get("standing")) then
		state.wall, state.goal = nil, nil
		entity:stop_walking()
	end
	if blocked and not state.wall then
		state.wall = wall_ahead()
	end
	return state.wall
end

-- In front of a wall, on the side where this machine is.
local function before(place, distance)
	local out = place.forward
	if vector.dot(out, entity.position - place.position) < 0 then
		out = -out
	end
	return place.position + out * distance
end

local function burn(share)
	mates.rules():send("burn", me.burn * share)
	world.find("Furnace"):send("struck", entity.position)
end

function start()
	state.bearing = math.random() * 90 - 45
	entity:set("middle", middle[settings.kind])
	entity:set("armoured", settings.kind == "breaker")
	state.last = entity.position
	show("walk")
	if settings.kind == "colossus" then
		mates.rules():set("boss", 1)
		audio.play("colossus", { on = entity })
	end
end

-- Scrapper

local function scrapper(dt)
	if state.mode == "bite" then
		local prey = state.aim
		if prey and prey.valid then
			face(prey.position, dt, 300)
		end
		if state.since > 0.28 and not state.done then
			state.done = true
			if state.goal == nil and prey and prey.valid then
				if prey:has_tag("worker") then
					if vector.magnitude(prey.position - entity.position) < 2.2 then
						prey:send("hurt", { amount = me.bite, from = entity.position })
					end
				elseif prey:has_tag("place") then
					prey:send("saw", entity.position)
				else
					burn(1)
				end
			end
			local ahead = entity.forward
			effects.play("saw_sparks", { at = entity.position + ahead * 1.0 + vector.create(0, 0.5, 0), direction = vector.create(0, 1, 0) - ahead * 0.6 })
			audio.play("saw", { at = entity.position })
		end
		if state.since > me.every then
			enter("go")
			state.think = 0
		end
		return
	end
	state.think -= dt
	if state.think > 0 then
		return
	end
	state.think = 0.35
	local at = entity.position
	local prey, far = mates.nearest("worker", at, 7, mates.standing)
	local centre = furnace()
	local to_fire = vector.magnitude(mates.flat(centre - at))
	local function bite(what)
		entity:stop_walking()
		state.goal, state.aim, state.done = nil, what, false
		enter("bite")
		show("attack", true)
	end
	if prey and far < reach.scrapper then
		bite(prey)
	elseif to_fire < 4.9 and not (prey and far < 4) then
		bite(world.find("Furnace"))
	elseif prey then
		entity:follow(prey, 1.2)
		show("walk")
	else
		local wall = wall_in_the_way(entity.walking == "unreachable" or state.stuck > 2)
		if wall then
			local spot = before(wall, 1.1)
			if vector.magnitude(mates.flat(spot - at)) < 1.3 then
				bite(wall)
			else
				walk(spot)
			end
		elseif entity.walking ~= "walking" and entity.walking ~= "planning" then
			walk(beside_furnace(4.4))
		end
		show("walk")
	end
end

-- Breaker

local function breaker(dt)
	if state.mode == "go" then
		state.think -= dt
		if state.think > 0 then
			return
		end
		state.think = 0.4
		local wall = if state.done then nil else wall_ahead()
		local spot, look
		if wall then
			spot, look = before(wall, 3.4), wall.position
		else
			local centre = furnace()
			local way = mates.unit(mates.flat(entity.position - centre))
			spot, look = beside_furnace(6.4), centre
			if vector.magnitude(mates.flat(entity.position - centre)) < 7 then
				spot = entity.position
			end
			_ = way
		end
		if vector.magnitude(mates.flat(spot - entity.position)) < 1.1 then
			entity:stop_walking()
			state.aim, state.goal = wall, look
			enter("turn")
			show("idle")
		else
			if not state.goal or vector.magnitude(spot - state.goal) > 1 or entity.walking == "idle" or entity.walking == "arrived" then
				walk(spot)
			end
			if entity.walking == "unreachable" then
				state.done = false
			end
			show("walk")
		end
	elseif state.mode == "turn" then
		if face(state.goal, dt, 80) < 3 or state.since > 3 then
			enter("wind")
			entity:set("winding", true)
			show("wind", true)
			audio.play("wind_up", { at = entity.position })
			effects.play("wind_up", { on = entity, at = vector.create(0, 1.36, 1.1), direction = vector.create(0, 0.2, 1) })
		end
	elseif state.mode == "wind" then
		if state.since > 0.95 then
			enter("charge")
			entity:set("winding", false)
			state.last = entity.position
			show("walk")
		end
	elseif state.mode == "charge" then
		entity.velocity = entity.forward * 7.5
		local wall = state.aim
		local gone = vector.magnitude(entity.position - state.last)
		local near = if wall then vector.magnitude(mates.flat(wall.position - entity.position)) < 2.05
			else vector.magnitude(mates.flat(furnace() - entity.position)) < 4.9
		for _, worker in world.find_all("worker") do
			if vector.magnitude(worker.position - (entity.position + entity.forward * 1.3)) < 1.5 then
				worker:send("hurt", { amount = me.bite, from = entity.position })
				near = true
			end
		end
		if near or gone > 4.5 then
			entity.velocity = vector.zero
			show("attack", true)
			local nose = entity.position + entity.forward * 1.9 + vector.create(0, 0.9, 0)
			audio.play("ram", { at = nose })
			effects.play("strong_sparks", { at = nose, direction = -entity.forward + vector.create(0, 0.6, 0) })
			if wall then
				wall:send("ram", nose)
				state.done = true
			elseif vector.magnitude(mates.flat(furnace() - entity.position)) < 5.6 then
				burn(1)
			end
			enter("rest")
		end
	elseif state.mode == "rest" then
		-- It backs off for the next run.
		if state.since > 0.5 and state.since < 1.5 and not state.aim then
			entity.velocity = entity.forward * -1.6
			show("walk")
		elseif state.since >= me.every then
			entity.velocity = vector.zero
			state.goal, state.think = nil, 0
			enter("go")
		else
			entity.velocity = vector.zero
		end
	end
end

-- Spitter

local function spitter(dt)
	if state.mode == "spit" then
		face(state.goal, dt, 160)
		if state.since > 0.42 and not state.done then
			state.done = true
			local from = entity.position + vector.create(0, 2.15, 0) + entity.forward * 0.3
			local goal = state.goal
			local prey = state.aim
			if prey and prey.valid and prey:has_tag("worker") then
				-- It aims at where somebody will be, not well.
				goal = prey.position + mates.flat(prey.velocity) * 0.6
			end
			goal += vector.create(math.random() - 0.5, 0, math.random() - 0.5) * 1.6
			local way = goal - from
			local time = 0.75 + vector.magnitude(mates.flat(way)) / 16
			local speed = way / time + vector.create(0, 0.5 * 9.81 * time, 0)
			world.spawn("slag", from, { properties = { way = speed, bite = me.bite, burn = me.burn } })
			audio.play("spit", { at = from })
			effects.play("slag_splash", { at = from, size = 0.4, amount = 0.3 })
		end
		if state.since > 1 then
			show("idle")
		end
		if state.since > me.every then
			state.goal = nil
			enter("go")
		end
		return
	end
	state.think -= dt
	if state.think > 0 then
		return
	end
	state.think = 0.4
	local at, centre = entity.position, furnace()
	local prey, far = mates.nearest("worker", at, reach.spitter, mates.standing)
	local to_fire = vector.magnitude(mates.flat(centre - at))
	-- Two lumps over a wall are enough, then it comes closer until it sees somebody.
	local mouth = at + vector.create(0, 2, 0)
	local seen = false
	if prey then
		local hit = world.raycast(mouth, prey.position + vector.create(0, 1.2, 0) - mouth, far + 3, entity)
		seen = hit ~= nil and hit.entity == prey
	end
	state.blind = if seen then 0 else (state.blind or 0)
	if prey and far > 3 and state.blind < 2 then
		state.blind += if seen then 0 else 1
		state.aim, state.goal = prey, prey.position
	elseif to_fire < 11 then
		state.aim, state.goal = nil, centre + vector.create(0, 1.5, 0)
	else
		if entity.walking ~= "walking" and entity.walking ~= "planning" then
			walk(beside_furnace(10))
		end
		show("walk")
		return
	end
	entity:stop_walking()
	state.done = false
	enter("spit")
	show("attack", true)
end

-- Colossus

local function colossus(dt)
	if state.mode == "smash" then
		if state.since < 0.7 and state.goal then
			face(state.goal, dt, 70)
		end
		if state.since > 0.90 and not state.done then
			state.done = true
			local at = entity.position + entity.forward * 2.0
			effects.play("stomp", { at = at + vector.create(0, 0.15, 0), size = 1.5 })
			effects.play("strong_sparks", { at = at + vector.create(0, 0.3, 0) })
			audio.play("smash", { at = at })
			mates.splash(at, 3.4, me.bite, 0)
			for _, place in world.find_all("place") do
				if place:get("standing") and vector.magnitude(mates.flat(place.position - at)) < 3.4 then
					place:send("ram", at + vector.create(0, 1.2, 0))
				end
			end
			world.blast(at, 2.6, 900, 5)
			if vector.magnitude(mates.flat(furnace() - at)) < 4.6 then
				burn(1)
			end
		end
		if state.since > me.every then
			state.goal, state.think = nil, 0
			enter("go")
		elseif state.since > 1.65 then
			show("idle")
		end
		return
	end
	if state.clip == "walk" and state.since % 0.75 < dt then
		audio.play("stomp", { at = entity.position })
		effects.play("stomp", { at = entity.position + vector.create(0, 0.1, 0), size = 0.6, amount = 0.5 })
	end
	state.think -= dt
	if state.think > 0 then
		return
	end
	state.think = 0.35
	local at, centre = entity.position, furnace()
	local function smash(goal)
		entity:stop_walking()
		state.goal, state.done = goal, false
		enter("smash")
		show("attack", true)
	end
	local prey = mates.nearest("worker", at, 4, mates.standing)
	if prey then
		smash(prey.position)
	elseif vector.magnitude(mates.flat(centre - at)) < 6.2 then
		smash(centre)
	else
		local wall = wall_in_the_way(entity.walking == "unreachable")
		if wall then
			local spot = before(wall, 2.3)
			if vector.magnitude(mates.flat(spot - at)) < 1.2 then
				smash(wall.position)
			else
				walk(spot)
			end
		elseif entity.walking ~= "walking" and entity.walking ~= "planning" then
			walk(beside_furnace(5.4))
		end
		show("walk")
	end
end

local minds = { scrapper = scrapper, breaker = breaker, spitter = spitter, colossus = colossus }

function fixed_update(dt)
	if state.dead then
		return
	end
	if mates.halted() then
		if not state.halted then
			state.halted = true
			entity:stop_walking()
			entity.velocity = vector.zero
			show("idle")
		end
		return
	elseif state.halted then
		state.halted = false
		state.goal, state.think = nil, 0
		if state.mode ~= "go" then
			enter("go")
		end
	end
	state.since += dt
	-- Whoever does not get on looks for another way.
	if state.mode == "go" then
		if vector.magnitude(entity.position - state.last) > 0.6 then
			state.last, state.stuck = entity.position, 0
		else
			state.stuck += dt
			if state.stuck > 5 then
				state.stuck, state.goal, state.wall, state.done = 0, nil, nil, false
				state.bearing = math.random() * 180 - 90
				entity:stop_walking()
			end
		end
	end
	minds[settings.kind](dt)
end

-- Hurt machines are hot, and so is a breaker that is about to run. What lies there gets hotter until
-- it bursts.
local hot = 0
function frame_update()
	local hp, most = entity:get("hp"), entity:get("hp_most")
	if not hp or not most then
		return
	end
	local now = if hp <= 0 then 1 elseif entity:get("winding") then 0.6 else 0.3 * (1 - hp / most)
	if now ~= hot then
		hot = now
		local slowly = { seconds = if hp <= 0 then 1.2 else 0.4 }
		entity:set_glow(vector.create(0.32, 0.042, 0.004) * hot * hot, slowly)
		entity:set_tint(vector.one * (1 - 0.35 * hot), slowly)
	end
end

-- Seconds that a machine lies there before it bursts.
local lies = { scrapper = 1.3, breaker = 2.0, spitter = 1.6, colossus = 3.0 }
-- What a rivet pushes, by what they weigh.
local weight = { scrapper = 1, breaker = 5, spitter = 2, colossus = 18 }

local function burst()
	local at = entity.position + vector.create(0, 0.5, 0)
	local big = settings.kind ~= "scrapper"
	effects.play(if settings.kind == "colossus" then "big_boom" else "boom", { at = at, size = if big then 1.3 else 0.9 })
	audio.play(if settings.kind == "colossus" then "big_boom" else "boom", { at = at })
	mates.rules():call("wreck", at, if settings.kind == "colossus" then 14 elseif big then 7 else 4)
	local pieces = if settings.kind == "colossus" then 6 elseif big then 2 else 1
	for _ = 1, pieces do
		local side = vector.create(math.random() - 0.5, 0, math.random() - 0.5) * (if pieces > 1 then 2 else 0.4)
		world.spawn("scrap", entity.position + side + vector.create(0, 0.15, 0), { properties = { worth = me.scrap // pieces } })
	end
	entity:destroy()
end

local function die(way, at)
	state.dead = true
	entity:remove_tag("machine")
	entity:add_tag("broken")
	entity:set("winding", false)
	entity:stop_walking()
	effects.play("strong_sparks", { at = at, direction = vector.create(0, 1, 0) - way * 0.5 })
	effects.play("steam", { on = entity, at = vector.create(0, entity:get("middle"), 0) })
	audio.play("ram", { at = at })
	entity:go_limp({ push = (way * 160 + vector.create(0, 60, 0)) * weight[settings.kind], at = at, stiff = 0.35, soften = 0.8 })
	mates.rules():send("machine_down", { kind = settings.kind })
	task.delay(lies[settings.kind], burst)
end

function on_event(name, data)
	if name ~= "hit" then
		return
	end
	local way = mates.unit(entity.position - (data.from or data.at) + vector.create(0, 0.5, 0))
	local push = { push = way * math.min(12, data.amount) * 4 * weight[settings.kind], at = data.at }
	if state.dead then
		-- It lies there, and is only pushed around.
		entity:go_limp(push)
		return
	end
	local amount = data.amount
	if settings.kind == "breaker" and not data.blast then
		-- Its front is thick. The open fire at its back is not.
		local way = mates.unit(mates.flat(data.from - entity.position))
		local side = vector.dot(way, entity.forward)
		amount *= if side > 0.3 then 0.35 elseif side < -0.5 then 2 else 0.8
		if side < -0.5 then
			effects.play("strong_sparks", { at = data.at, size = 0.6 })
		end
	elseif settings.kind == "colossus" and not data.blast and data.at.y - entity.position.y > 2.5 then
		amount *= 1.3
	end
	local hp = entity:get("hp") - amount
	entity:set("hp", hp)
	if settings.kind == "colossus" then
		mates.rules():set("boss", math.max(0, hp / entity:get("hp_most")))
	end
	if hp <= 0 then
		die(way, data.at)
	else
		entity:flinch(push)
	end
end
