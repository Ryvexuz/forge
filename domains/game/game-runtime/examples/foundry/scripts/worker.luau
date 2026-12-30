-- Somebody who defends the furnace: walking, looking, shooting, carrying, mending.
local plan = require("./lib/plan")
local mates = require("./lib/mates")

local settings = parameters({ speed = 4.3, run = 1.45, jump = 4.7 })
-- Metres per second with the gun up, forwards and backwards, and how quickly somebody starts, stops
-- and changes their way, in metres per second each second.
local steady, backwards = 3.3, 2.5
local starts, stops, floats = 15, 21, 4

replicate({
	hp = "all",
	hp_most = "all",
	yaw = "all",
	pitch = "all",
	loaded = "all",
	down = "all",
	working = "all",
	seat = "all",
	chosen = "owner",
	wounds = "owner",
	-- The gun. Everybody sees how hot it is.
	gun = "all",
	jammed = "owner",
	pause = "owner",
	power = "owner",
	-- Seconds for which the gun stays up
	ready = "owner",
	cooling = "owner",
	quick = "owner",
	strikes = "owner",
	-- What this player has set
	sense = "owner",
	upside = "owner",
	help = "owner",
	-- What E would do now
	prompt = "owner",
	progress = "owner",
})

local state = persist({ hurt_at = -10, rises_at = 0, held = 0, held_on = "", gun = nil, hod = nil, lean = 0, turns = false })

local function drop(thing)
	thing:detach()
	thing.velocity = entity.velocity + vector.create(math.random() - 0.5, 1.5, math.random() - 0.5)
end

local function take_coal(heap)
	state.hod = world.spawn("hod", heap.position + vector.create(0, 1.2, 0))
	state.hod:attach_to(entity, { joint = "load", seconds = 0.35 })
	entity:set("loaded", true)
end

-- The coal is in the fire, or on the ground.
local function lose_coal(falls)
	entity:set("loaded", false)
	local hod = state.hod
	state.hod = nil
	if hod and hod.valid then
		if falls then
			drop(hod)
			task.delay(5, function()
				if hod.valid then
					hod:destroy()
				end
			end)
		else
			hod:destroy()
		end
	end
end

calls({
	set_up = {
		to = "server",
		args = { "number", "boolean", "number" },
		run = function(_, sense, upside, help)
			entity:set("sense", math.clamp(sense, 0.2, 3))
			entity:set("upside", upside)
			entity:set("help", math.clamp(math.floor(help), 0, 2))
		end,
	},
	push = {
		to = "owner",
		args = { "string" },
		run = function(text)
			world.find("Display"):send("say", text)
		end,
	},
})

function start()
	for key, value in
		{
			hp = 100, hp_most = 100, pitch = -8, gun = 0, pause = 0, power = 1, cooling = 1, quick = 1, sense = 1, help = 1,
			progress = 0, ready = 0, chosen = 0, strikes = 0, wounds = 0, prompt = "", jammed = false, loaded = false, down = false,
			working = false, upside = false,
		}
	do
		entity:set(key, value)
	end
	state.gun = world.spawn("rivet_gun", entity.position + vector.create(0, 1.2, 0))
	state.gun:attach_to(entity, { joint = "gun" })
end

function on_destroy()
	for _, thing in { state.gun or false, state.hod or false } do
		if thing and thing.valid then
			thing:destroy()
		end
	end
end

function client_start()
	if net.is_mine(entity) then
		input.hold_mouse(true)
		entity:call("set_up", save.get("sense", 1), save.get("upside", false), save.get("help", 1))
	end
end

local function eye()
	local _, right = mates.ways(entity:get("yaw"), 0)
	return entity.position + vector.create(0, 1.58, 0) + right * 0.55
end

-- The machine that a steady hand would shoot at: near the middle of the view and in sight.
local function target(widest, reach)
	local from, ahead = eye(), mates.ways(entity:get("yaw"), entity:get("pitch"))
	local found, best = nil, math.cos(math.rad(widest))
	for _, machine in world.find_all("machine") do
		local way = machine.position + vector.create(0, machine:get("middle") or 0.7, 0) - from
		local far = vector.magnitude(way)
		local straight = vector.dot(way, ahead) / math.max(far, 0.1)
		if far < reach and straight > best then
			local hit = world.raycast(from, way, far + 1, entity)
			if hit and hit.entity == machine then
				found, best = way, straight
			end
		end
	end
	return found
end

local function look(dt)
	local yaw, pitch, sense = entity:get("yaw"), entity:get("pitch"), entity:get("sense")
	local up = if entity:get("upside") then -1 else 1
	yaw -= (input.value("look_x") * 13 + input.value("turn_x") * 170 * dt) * sense
	pitch -= (input.value("look_y") * 13 + input.value("turn_y") * 110 * dt) * sense * up
	local help = entity:get("help")
	if help > 0 and input.down("fire") and not entity:get("loaded") then
		local way = target(if help == 2 then 180 else 7, if help == 2 then 24 else 30)
		if way then
			local share = math.min(1, dt * (if help == 2 then 12 else 5))
			local flat = vector.magnitude(mates.flat(way))
			yaw += mates.turn(yaw, mates.yaw(way)) * share
			pitch += (math.deg(math.atan2(way.y, flat)) - pitch) * share
		end
	end
	entity:set("yaw", yaw % 360)
	entity:set("pitch", math.clamp(pitch, -55, 60))
end

local function shoot()
	local ahead, right = mates.ways(entity:get("yaw"), entity:get("pitch"))
	local up = vector.cross(right, ahead)
	local loose = 0.006 + 0.012 * entity:get("gun") / 100
	local way = mates.unit(ahead + right * (math.random() - 0.5) * loose * 2 + up * (math.random() - 0.5) * loose * 2)
	local from = eye()
	local hit = net.raycast(from, way, 70, entity)
	-- The gun is where the hands have it.
	local muzzle = entity:joint_place("gun") + ahead * 0.60
	local goal = if hit then hit.point else from + way * 70
	audio.play("rivet", { at = muzzle })
	effects.play("muzzle", { at = muzzle, direction = way })
	if vector.magnitude(goal - muzzle) > 2 then
		effects.play("tracer", { at = muzzle, direction = goal - muzzle })
	end
	entity:animate("shot")
	if not hit then
		return
	end
	local other = hit.entity
	if mates.is_iron(other) then
		effects.play(if other:get("armoured") then "weak_sparks" else "sparks", { at = hit.point, direction = hit.normal })
		audio.play("hit_iron", { at = hit.point })
	else
		effects.play("chips", { at = hit.point, direction = hit.normal })
		audio.play("hit_stone", { at = hit.point })
	end
	if net.is_server() then
		entity:set("strikes", entity:get("strikes") + (if other:has_tag("machine") then 1 else 0))
		local heat = mates.rules():get("heat")
		local amount = 10 * entity:get("power") * plan.fire(heat)
		if mates.is_iron(other) or other:has_tag("barrel") then
			other:send("hit", { amount = amount, at = hit.point, from = from, by = entity })
		elseif other:has_tag("wall") then
			other:strike(240, hit.point - hit.normal * 0.1, 0.42)
		elseif other:has_tag("crate") then
			other:strike(200, hit.point, 0.6)
		end
	end
end

local function gun(dt, busy)
	local heat, pause = entity:get("gun"), entity:get("pause") - dt
	if input.down("fire") and not busy and pause <= 0 and not entity:get("jammed") then
		shoot()
		pause = 0.125
		heat += 5.2 * entity:get("cooling")
		if heat >= 100 then
			heat = 100
			entity:set("jammed", true)
			audio.play("overheat", { at = entity.position })
			effects.play("steam", { at = entity.position + vector.create(0, 1.3, 0) })
		end
	elseif pause < -0.25 then
		heat = math.max(0, heat - 42 * dt)
		if heat < 30 then
			entity:set("jammed", false)
		end
	end
	entity:set("gun", heat)
	entity:set("pause", math.max(pause, -1))
end

-- What E does here: a text, seconds to hold, a function, and what is missing for it.
local function chance()
	local rules, at = mates.rules(), entity.position
	local scrap = rules:get("scrap")
	local furnace = world.find("Furnace")
	if entity:get("loaded") then
		if vector.magnitude(mates.flat(furnace.position - at)) < 5.2 then
			return "Feed the fire", 0.25, function()
				lose_coal(false)
				rules:send("coal")
				local way = mates.unit(mates.flat(at - furnace.position))
				effects.play("feed", { at = furnace.position + way * 2.6 + vector.create(0, 1.2, 0), direction = way + vector.create(0, 0.6, 0) })
				audio.play("feed", { at = furnace.position + way * 2.6 })
			end
		end
		return nil
	end
	local friend = mates.nearest("worker", at, 2, function(other)
		return other ~= entity and other:get("down")
	end)
	if friend then
		return `Help {net.player_name(net.owner(friend) or 0) or "them"} up`, 1.4, function()
			friend:send("rise")
		end
	end
	local heap = mates.nearest("coal", at, 3.4)
	if heap then
		return "Take coal", 0.35, function()
			take_coal(heap)
			effects.play("coal_dust", { at = at + vector.create(0, 1, 0) })
			audio.play("coal", { at = at })
		end
	end
	local site = mates.nearest("site", at, 2.4, function(other)
		return other:get("level") < #plan.gun_costs
	end)
	if site then
		local level = site:get("level")
		local cost = plan.gun_costs[level + 1]
		return `{if level == 0 then "Build a steam gun" else "Make the steam gun stronger"}: {cost} scrap`, 1.6, function()
			rules:send("scrap", -cost)
			site:send("build")
		end, scrap < cost
	end
	local place = mates.nearest("place", at, 2.7, function(other)
		return not other:get("standing")
	end)
	if place then
		local brick = place:get("brick")
		local cost = if brick then plan.wall_cost else plan.barricade_cost
		return `{if brick then "Mend the wall" else "Build a barricade"}: {cost} scrap`, 1.2, function()
			rules:send("scrap", -cost)
			place:send("build")
		end, scrap < cost
	end
	if rules:get("iron") <= rules:get("iron_most") - 5 and vector.magnitude(mates.flat(furnace.position - at)) < 5.2 then
		if rules:get("heat") < plan.cold then
			return "!Cold iron cannot be mended. Bring coal", 1.2, function() end, true
		end
		local cost = plan.iron_cost
		return `Mend the furnace: {cost} scrap`, 1.2, function()
			rules:send("scrap", -cost)
			rules:send("mend")
			effects.play("done", { at = at })
		end, scrap < cost
	end
	if rules:get("phase") == "rest" and mates.nearest("bell", at, 2.4) then
		return `Ring for wave {rules:get("wave") + 1}`, 0.6, function()
			rules:send("ring")
			world.find("Bell"):send("ring")
		end
	end
	return nil
end

local function use(dt)
	local text, seconds, run, poor = chance()
	entity:set("prompt", if text then (if poor then "!" .. text else text) else "")
	local works = false
	if text and not poor and input.down("use") and state.held >= 0 then
		if state.held_on ~= text then
			state.held, state.held_on = 0, text
		end
		local before = state.held
		state.held += dt
		works = seconds > 1
		if works and before // 0.35 ~= state.held // 0.35 then
			local ahead = mates.ways(entity:get("yaw"), 0)
			effects.play("weld", { at = entity.position + ahead * 1.1 + vector.create(0, 0.9, 0) })
			audio.play("mend", { at = entity.position + ahead })
		end
		if state.held >= seconds then
			run()
			-- The key has to be let go before it does something again.
			state.held, state.held_on = -1, ""
		end
	elseif not input.down("use") then
		state.held, state.held_on = 0, ""
	end
	entity:set("working", works)
	entity:set("progress", if text and state.held > 0 and seconds > 0.3 then math.min(1, state.held / seconds) else 0)
end

function control(dt)
	local down = entity:get("down")
	if mates.halted() then
		entity.velocity = vector.create(0, entity.velocity.y, 0)
		entity:animate("ahead", 0)
		entity:animate("side", 0)
		return
	end
	look(dt)
	local yaw = entity:get("yaw")
	local ahead, right = mates.ways(yaw, 0)
	local x, z = input.value("move_x"), input.value("move_z")
	local way = right * x - ahead * z
	if vector.magnitude(way) > 1 then
		way = mates.unit(way)
	end
	local loaded, working = entity:get("loaded"), entity:get("working")
	local fires = input.down("fire") and not loaded and not working and not down
	local ready = if fires then 1.4 elseif loaded or working or down then 0 else math.max(0, entity:get("ready") - dt)
	entity:set("ready", ready)
	local speed = settings.speed
	if ready > 0 then
		speed = steady + (backwards - steady) * math.max(0, -vector.dot(way, ahead))
	elseif loaded then
		speed *= 0.92
	elseif input.down("run") then
		speed *= settings.run
	end
	speed *= entity:get("quick")
	if down or working or entity.limp then
		way = vector.zero
	end
	-- A body has weight: it takes some steps to get going and to stop, and in the air it only goes on.
	local old = entity.velocity
	local flat, falls = mates.flat(old), math.abs(old.y) > 0.6
	local change = way * speed - flat
	local most = (if falls then floats elseif vector.dot(change, flat) < 0 then stops else starts) * dt
	local now = if vector.magnitude(change) > most then flat + mates.unit(change) * most else way * speed
	local fall = old.y
	if input.pressed("jump") and not down and math.abs(old.y) < 0.05 then
		fall = settings.jump
	end
	entity.velocity = now + vector.create(0, fall, 0)

	-- People run where they look, so the body turns to where it goes. With the gun up it stays behind
	-- the gun, and only the hips go along to the side.
	local body = entity.rotation.y
	local goes = vector.magnitude(way) > 0.1
	local goal = body
	if ready > 0 then
		goal = yaw
		if goes then
			local off = mates.turn(yaw, mates.yaw(way))
			if math.abs(off) > 100 then
				off = mates.turn(180, off)
			end
			goal += math.clamp(off * 0.4, -34, 34)
		end
	elseif goes then
		goal = mates.yaw(way)
	elseif not loaded and math.abs(mates.turn(body, yaw)) > 75 then
		state.turns = true
	end
	if goes or ready > 0 then
		state.turns = false
	elseif state.turns then
		goal = yaw
		state.turns = math.abs(mates.turn(body, yaw)) > 8
	end
	local turn = mates.turn(body, goal) * (1 - math.exp(-dt * (if ready > 0 then 18 elseif goes then 11 else 7)))
	turn = math.clamp(turn, -620 * dt, 620 * dt)
	body += turn
	entity.rotation = vector.create(0, body % 360, 0)
	local front, side = mates.ways(body, 0)
	-- Whoever turns on the spot takes small steps.
	local steps = if goes then 0 else math.clamp(turn / dt / 200, -0.9, 0.9)
	entity:animate("ahead", vector.dot(now, front))
	entity:animate("side", vector.dot(now, side) - steps)
	entity:animate("loaded", loaded)
	entity:animate("working", working)
	entity:animate("ready", ready > 0)
	-- With the gun up the chest follows the look. Otherwise it moves as it does when somebody runs,
	-- and leans into starts, stops and turns.
	local far = if down then nil else eye() + mates.ways(yaw, entity:get("pitch")) * 30
	entity:aim("chest", if ready > 0 then far else nil, { limit = 80, seconds = 0.14 })
	entity:aim("head", if ready > 0 or math.abs(mates.turn(body, yaw)) < 100 then far else nil, { limit = 60 })
	local push = vector.dot((now - flat) / dt, front) * 0.013 + vector.dot(now, front) * 0.017
	state.lean += (push - state.lean) * math.min(1, dt * 9)
	entity:aim("spine", if down or working or ready > 0 then nil else eye() + (front - vector.create(0, state.lean, 0)) * 30, { limit = 30 })
	gun(dt, down or loaded or working)
	if net.is_server() then
		if down then
			entity:set("prompt", "")
			entity:set("progress", 0)
			entity:set("working", false)
		else
			use(dt)
		end
	end
end

function fixed_update(dt)
	if mates.halted() then
		return
	end
	local now = world.time()
	if entity:get("down") then
		if now >= state.rises_at then
			local spot = world.find_all("start")[(entity:get("seat") - 1) % 4 + 1]
			entity.position = spot.position
			on_event("rise")
		end
		return
	end
	if now > state.hurt_at + 4 then
		entity:set("hp", math.min(entity:get("hp_most"), entity:get("hp") + 9 * dt))
	end
end

function on_event(name, data)
	if name == "hurt" and not entity:get("down") and not mates.halted() then
		local grade = plan.grades[mates.rules():get("grade")]
		local hp = entity:get("hp") - data.amount * grade.harm
		local way = mates.unit(mates.flat(entity.position - data.from))
		local chest = entity.position + vector.create(0, 1.3, 0) - way * 0.2
		state.hurt_at = world.time()
		entity:set("wounds", entity:get("wounds") + 1)
		audio.play("hurt", { at = entity.position })
		if hp <= 0 then
			hp = 0
			entity:set("down", true)
			state.rises_at = world.time() + 7
			audio.play("fall", { at = entity.position })
			lose_coal(true)
			drop(state.gun)
			-- Not like a sack: the strength goes in half a second.
			entity:go_limp({ push = way * 110 + vector.create(0, 25, 0), at = chest, stiff = 0.5, soften = 0.5 })
		else
			entity:flinch({ push = way * math.min(80, 25 + data.amount * 2), at = chest })
		end
		entity:set("hp", hp)
	elseif name == "rise" and entity:get("down") then
		entity:set("down", false)
		entity:get_up({ seconds = 0.6, when_free = true })
		state.gun:attach_to(entity, { joint = "gun", seconds = 0.4 })
		entity:set("hp", entity:get("hp_most") * 0.6)
		effects.play("done", { on = entity })
		audio.play("rise", { at = entity.position })
	elseif name == "card" then
		if data == "rivets" then
			entity:set("power", entity:get("power") * 1.25)
		elseif data == "jacket" then
			entity:set("cooling", entity:get("cooling") * 0.72)
		elseif data == "boots" then
			entity:set("quick", entity:get("quick") * 1.12)
		elseif data == "heart" then
			entity:set("hp_most", entity:get("hp_most") + 35)
			entity:set("hp", entity:get("hp_most"))
		end
	elseif name == "animation" and data.name == "step" and data.weight > 0.4 then
		audio.play("step", { at = entity.position })
	end
end
