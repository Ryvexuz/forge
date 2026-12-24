--!strict
-- The clock, winning, losing and trying again.
local settings = parameters({ seconds = 60, next_level = "" })
local state = persist({ left = 0, over = false })

local function show_clock()
	ui.text("clock", string.format("%d", state.left), { x = 0.48, size = 0.06 })
end

local function finish()
	state.over = true
	world.broadcast("game_over")
end

local function lose(reason: string)
	finish()
	game.lose(reason)
	ui.menu("lost", reason, { "Try again" })
end

local function run_clock()
	task.every(1, function(): boolean?
		if state.over then
			return false
		end
		state.left -= 1
		show_clock()
		if state.left <= 0 then
			lose("Time is up.")
		end
		return nil
	end)
end

function start()
	state.left = settings.seconds
	show_clock()
	run_clock()
end

-- Timers end when the script is reloaded.
on_reload = run_clock

function on_event(name: string, data: any)
	if name == "menu" and data.menu == "lost" then
		game.restart()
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
		game.win(`You escaped with {state.left} seconds left.`)
	end
end
