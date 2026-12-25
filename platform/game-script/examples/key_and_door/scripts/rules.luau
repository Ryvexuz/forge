--!strict
-- Who plays which figure, the clock, winning, losing and trying again.
local settings = parameters({ seconds = 60, next_level = "" })
local state = persist({ over = false, lost = false })

replicate({ left = "all", lost = "all" })
calls({
	try_again = {
		to = "server",
		from = "anyone",
		run = function()
			if state.lost then
				game.restart()
			end
		end,
	},
})

function on_player_joined(player: number)
	local figure = world.find("Player")
	if not figure or net.owner(figure) then
		-- The first one takes the figure that stands in the level, the others stand beside it.
		local side = if player % 2 == 0 then 1.5 else -1.5
		local at = vector.create(side * (player // 2 % 7), 0.91, 9)
		figure = world.spawn("player", at)
	end
	net.set_owner(figure :: Entity, player)
end

function on_player_left(player: number)
	for _, figure in world.find_all("player") do
		if net.owner(figure) == player then
			figure:destroy()
		end
	end
end

local function finish()
	state.over = true
	world.broadcast("game_over")
end

local function lose(reason: string)
	finish()
	state.lost = true
	game.lose(reason)
	entity:set("lost", reason)
end

local function run_clock()
	task.every(1, function(): boolean?
		if state.over then
			return false
		end
		-- A server waits for its first player.
		if #net.players() == 0 then
			return nil
		end
		local left = entity:get("left") - 1
		entity:set("left", left)
		if left <= 0 then
			lose("Time is up.")
		end
		return nil
	end)
end

function start()
	entity:set("left", settings.seconds)
	run_clock()
end

-- Timers end when the script is reloaded.
on_reload = run_clock

-- What follows runs on the computer of every player.

local function show()
	local left, lost = entity:get("left"), entity:get("lost")
	if left then
		ui.text("clock", string.format("%d", left), { x = 0.48, size = 0.06 })
	end
	if lost then
		ui.menu("lost", lost, { "Try again" })
	end
end

client_start = show
on_net_change = show

function on_event(name: string, data: any)
	if name == "menu" then
		if data.menu == "lost" then
			entity:call("try_again")
		end
	elseif state.over then
		return
	elseif name == "lost" then
		lose(data)
	elseif name == "reached_exit" then
		finish()
		if settings.next_level ~= "" then
			game.load_level(settings.next_level)
			return
		end
		local wins = save.get("wins", 0) + 1
		save.set("wins", wins)
		game.win(`You escaped with {entity:get("left")} seconds left.`)
	end
end
