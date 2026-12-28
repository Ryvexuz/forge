--!strict
-- What is on the screen: the title, a pause, the end, and how far the evening is.
local ended = false

local function rules(): Entity?
	return world.find("Evening")
end

local function press(act: () -> ())
	return function()
		audio.play("ui_press", { volume = 0.5 })
		act()
	end
end

local function resume()
	ui.close("pause")
	game.pause(false)
end

local function pause()
	game.pause(true)
	ui.open("pause", {
		resume = { on_press = press(resume) },
		again = { on_press = press(function()
			save.set("again", true)
			game.pause(false)
			game.restart()
		end) },
		quit = { on_press = press(game.quit) },
		screen = { on_back = resume },
	}, { modal = true, layer = 10 })
end

local function begin()
	ui.close("title")
	input.hold_mouse(true)
	world.broadcast("begin")
end

function start()
	if save.get("again", false) then
		save.set("again", false)
		begin()
		return
	end
	ui.open("title", {
		begin = { on_press = press(begin) },
		quit = { on_press = press(game.quit) },
	}, { modal = true })
end

-- Escape. Inside a menu it is the way back, and never gets here.
function on_quit()
	if ui.is_open("title") or ended then
		game.quit()
	else
		pause()
	end
end

function on_event(name: string, data: any)
	if name ~= "over" then
		return
	end
	ended = true
	audio.play(if data.won then "won" else "lost", { volume = 0.6 })
	ui.close("evening")
	task.delay(if data.won then 2.5 else 0.5, function()
		ui.open("end", {
			head = if data.won then "The ferry has landed" else "The ferry went by",
			text = if data.won
				then "Five lamps along the shore. Everybody gets home tonight."
				else "It was dark before the last lamp burned. The next one comes in the morning.",
			again = { on_press = press(function()
				save.set("again", true)
				game.restart()
			end) },
			quit = { on_press = press(game.quit) },
		}, { modal = true })
	end)
end

function frame_update(_dt: number)
	local evening = rules()
	if ended or not evening or ui.is_open("title") then
		return
	end
	local lit, all = evening:get("lit") or 0, #world.find_all("flame")
	local left = evening:get("left") or 0
	local phase = evening:get("phase")
	local line = if phase == "comes" then "The ferry has seen the lamps" elseif phase == "passes" then "Too late: the ferry goes by" else `Dark in {math.floor(left / 60)}:{string.format("%02d", math.floor(left % 60))}`
	local lamps = { gap = 12 }
	for number = 1, all do
		local burns = number <= lit
		table.insert(lamps, ui.column {
			key = `{number}`, width = 20, height = 20, radius = 10, transition = 0.6,
			background = if burns then "#ffc56a" else "#ffffff26", shadow = if burns then { "#ff9a3dcc", 22, 0, 0 } else { "#00000000", 0, 0, 0 },
		})
	end
	ui.show("evening", ui.column {
		through = true, align = "start", padding = { 48, 40 }, gap = 12,
		ui.row(lamps),
		ui.label { line, text_size = 26, weight = 600, color = "#fff3dc", text_shadow = { "#000000aa", 6, 0, 2 } },
	})
end
