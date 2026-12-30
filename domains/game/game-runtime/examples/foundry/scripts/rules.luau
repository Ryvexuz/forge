-- The course of a shift: players, waves and breaks, the fire, the scrap, winning and losing.
local plan = require("./lib/plan")
local mates = require("./lib/mates")

local settings = parameters({ shift = "day" })
local state = persist({
	queue = {},
	alive = 0,
	next_in = 0,
	gate = 0,
	grade = 2,
	harm = 1,
	bellows = 1,
	taken = {},
	seats = {},
})

replicate({
	phase = "all", -- "rest", "fight" or "over"
	wave = "all",
	waves = "all",
	left = "all",
	clock = "all",
	scrap = "all",
	heat = "all",
	iron = "all",
	iron_most = "all",
	boss = "all",
	cards = "all",
	won = "all",
	kills = "all",
	steam_kills = "all", -- how many of them the steam guns broke
	seconds = "all",
	score = "all",
	grade = "all",
	shift = "all",
	hits = "all",
})

-- Bits of machines that lie around at this computer.
local bits = {}

local function grade()
	return plan.grades[state.grade]
end

local function add(key, amount, most)
	local value = math.max(0, (entity:get(key) or 0) + amount)
	entity:set(key, if most then math.min(most, value) else value)
end

-- Three different cards that make sense now.
local function deal()
	local pool = table.clone(plan.card_names)
	local free = false
	for _, site in world.find_all("site") do
		free = free or site:get("level") < #plan.gun_costs
	end
	local broken = false
	for _, place in world.find_all("place") do
		broken = broken or (place:get("brick") and not place:get("standing"))
	end
	for index = #pool, 1, -1 do
		if (pool[index] == "steam" and not free) or (pool[index] == "masons" and not broken) then
			table.remove(pool, index)
		end
	end
	local out = {}
	for _ = 1, 3 do
		table.insert(out, table.remove(pool, math.random(#pool)))
	end
	return out
end

local function rest(seconds)
	entity:set("phase", "rest")
	entity:set("clock", seconds)
	state.taken = {}
end

local function fight()
	local number = entity:get("wave") + 1
	entity:set("wave", number)
	entity:set("phase", "fight")
	entity:set("cards", false)
	local wave = plan.shifts[settings.shift][number]
	-- More people, more machines.
	local share = 1 + 0.55 * (math.max(1, #net.players()) - 1)
	state.queue = {}
	for _, group in wave.groups do
		local kind, count = group[1], group[2]
		if kind ~= "colossus" then
			count = math.ceil(count * share - 0.01)
		end
		for _ = 1, count do
			table.insert(state.queue, kind)
		end
	end
	state.next_in = 1.5
	entity:set("left", #state.queue + state.alive)
	audio.play("horn")
	world.broadcast("wave", number)
end

local function finish(won)
	if entity:get("phase") == "over" then
		return
	end
	local waves = if won then entity:get("wave") else entity:get("wave") - 1
	add("score", math.floor((math.max(0, waves) * 100 + (if won then 500 + 5 * entity:get("iron") else 0)) * grade().score))
	entity:set("won", won)
	entity:set("phase", "over")
	world.find("Display"):call("keep", settings.shift, math.floor(entity:get("score")), won)
	world.broadcast("shift_over", won)
	if won then
		game.win("The furnace stands.")
	else
		game.lose("The furnace went cold.")
	end
end

local function spawn_next()
	local gates = world.find_all("gate")
	state.gate = state.gate % #gates + 1
	if math.random() < 0.35 then
		state.gate = state.gate % #gates + 1
	end
	local kind = table.remove(state.queue, 1)
	local gate = gates[state.gate]
	local side = vector.cross(gate.forward, vector.create(0, 1, 0)) * (math.random() * 2.4 - 1.2)
	local machine = plan.machines[kind]
	local hp = machine.hp * grade().hp
	if kind == "colossus" then
		hp *= 1 + 0.6 * (math.max(1, #net.players()) - 1)
	end
	world.spawn(kind, gate.position + side, { rotation = gate.rotation, properties = { hp = hp, hp_most = hp } })
	effects.play("arrive", { at = gate.position + side + vector.create(0, 0.8, 0) })
	audio.play("arrive", { at = gate.position + vector.create(0, 1, 0) })
	state.alive += 1
end

function start()
	state.grade = save.get("grade", 2)
	local g = grade()
	state.harm = g.harm
	entity:set("wave", 0)
	entity:set("waves", #plan.shifts[settings.shift])
	entity:set("left", 0)
	entity:set("scrap", plan.scrap)
	entity:set("heat", plan.heat)
	entity:set("iron", plan.iron)
	entity:set("iron_most", plan.iron)
	entity:set("kills", 0)
	entity:set("steam_kills", 0)
	entity:set("seconds", 0)
	entity:set("score", 0)
	entity:set("hits", 0)
	entity:set("grade", state.grade)
	entity:set("shift", settings.shift)
	entity:set("cards", false)
	rest(plan.first_rest)
end

function fixed_update(dt)
	if mates.halted() or #net.players() == 0 then
		return
	end
	add("seconds", dt)
	local phase = entity:get("phase")
	local cooling = plan.heat_per_second * grade().cooling * state.bellows
	add("heat", -cooling * dt * (if phase == "fight" then 1 else 0.35))
	local heat = entity:get("heat")
	if heat < plan.cold and phase == "fight" then
		-- Cold iron cracks.
		add("iron", -plan.cracks * (1 - heat / plan.cold) * state.harm * dt)
	end
	if entity:get("iron") <= 0 then
		finish(false)
	elseif phase == "rest" then
		add("clock", -dt)
		if entity:get("clock") <= 0 then
			fight()
		end
	else
		if #state.queue > 0 then
			state.next_in -= dt
			if state.next_in <= 0 and state.alive < 26 then
				spawn_next()
				state.next_in = plan.shifts[settings.shift][entity:get("wave")].gap * (0.7 + 0.6 * math.random())
			end
		elseif state.alive == 0 then
			if entity:get("wave") >= entity:get("waves") then
				finish(true)
			else
				rest(grade().rest)
				entity:set("cards", deal())
				audio.play("all_clear")
				world.broadcast("rest")
			end
		end
	end
end

local function take_card(worker, name)
	local card = plan.cards[name]
	if card.mine then
		worker:send("card", name)
	elseif name == "plates" then
		add("iron_most", 30)
		add("iron", 45, entity:get("iron_most"))
	elseif name == "bellows" then
		state.bellows *= 0.75
	elseif name == "masons" then
		for _, place in world.find_all("place") do
			if place:get("brick") then
				place:send("build")
			end
		end
	elseif name == "steam" then
		-- An empty base first, and then the weakest gun.
		local weakest = nil
		for _, site in world.find_all("site") do
			if not weakest or site:get("level") < weakest:get("level") then
				weakest = site
			end
		end
		if weakest then
			weakest:send("build")
		end
	end
	audio.play("card", { at = worker.position })
	effects.play("done", { on = worker })
end

local function worker_of(player)
	for _, worker in world.find_all("worker") do
		if net.owner(worker) == player then
			return worker
		end
	end
	return nil
end

calls({
	take = {
		to = "server",
		from = "anyone",
		args = { "number" },
		run = function(from, index)
			local cards, worker = entity:get("cards"), worker_of(from)
			local key = `p{from}`
			if entity:get("phase") == "rest" and cards and worker and not state.taken[key] and cards[index] then
				state.taken[key] = true
				worker:set("chosen", entity:get("wave"))
				take_card(worker, cards[index])
			end
		end,
	},
	again = {
		to = "server",
		from = "anyone",
		run = function()
			if entity:get("phase") == "over" or #net.players() == 1 then
				game.restart()
			end
		end,
	},
	leave = {
		to = "server",
		from = "anyone",
		run = function(from)
			if entity:get("phase") == "over" or #net.players() == 1 or from == net.player() then
				game.load_level("menu")
			end
		end,
	},
	-- Bits of a machine fly on each computer by themselves.
	wreck = {
		to = "all",
		args = { "vector", "number" },
		reliable = false,
		run = function(at, count)
			-- `frame_update` cannot destroy anything, and players have no timers. So the old bits go when
			-- new ones come: by then they have sunk into the ground.
			local now = world.time()
			while bits[1] and (now > bits[1].till or #bits > 60) do
				local old = table.remove(bits, 1).entity
				if old.valid then
					old:destroy()
				end
			end
			local names = { "wreck_a", "wreck_b", "wreck_c", "wreck_d" }
			for index = 1, count do
				local out = vector.create(math.random() * 2 - 1, 0.7 + math.random(), math.random() * 2 - 1)
				local bit = world.spawn(names[(index - 1) % 4 + 1], at + out * 0.3, {
					rotation = vector.create(math.random(360), math.random(360), 0),
					properties = { way = out * (2.4 + 1.6 * math.random()) },
				})
				table.insert(bits, { entity = bit, till = now + 8 })
			end
		end,
	},
})

function on_player_joined(player)
	local seat = 1
	while state.seats[`s{seat}`] do
		seat += 1
	end
	state.seats[`s{seat}`] = player
	local spot = world.find_all("start")[(seat - 1) % 4 + 1]
	local worker = world.spawn(`worker_{seat}`, spot.position, { rotation = spot.rotation, properties = { seat = seat, yaw = spot.rotation.y } })
	net.set_owner(worker, player)
end

function on_player_left(player)
	for key, who in state.seats do
		if who == player then
			state.seats[key] = nil
		end
	end
	local worker = worker_of(player)
	if worker then
		worker:destroy()
	end
	-- A server without anybody gets ready for the next ones.
	if entity:get("phase") == "over" and #net.players() == 0 then
		game.restart()
	end
end

function on_event(name, data)
	if entity:get("phase") == "over" then
		return
	end
	if name == "machine_down" then
		state.alive -= 1
		entity:set("left", #state.queue + state.alive)
		add("kills", 1)
		if data.steam then
			add("steam_kills", 1)
		end
		add("score", plan.machines[data.kind].score * grade().score)
		if data.kind == "colossus" then
			entity:set("boss", nil)
		end
	elseif name == "burn" then
		add("iron", -data * state.harm)
		add("hits", 1)
	elseif name == "coal" then
		add("heat", plan.coal, 100)
		add("score", 2)
	elseif name == "scrap" then
		add("scrap", data)
	elseif name == "mend" then
		add("iron", plan.iron_mended, entity:get("iron_most"))
		add("heat", -plan.iron_heat)
	elseif name == "ring" and entity:get("phase") == "rest" then
		-- Whoever does not need the break gets something for it.
		add("scrap", math.floor(entity:get("clock") / 2))
		entity:set("clock", 0)
	end
end
