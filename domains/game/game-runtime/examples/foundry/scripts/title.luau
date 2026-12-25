-- The title: choose a shift and a grade, change settings, read how to play.
local plan = require("./lib/plan")
local panels = require("./lib/panels")
local company = require("./lib/company")
local state = persist({ at = 0 })

calls({
	play = {
		to = "server",
		from = "anyone",
		args = { "string", "number" },
		run = function(from, shift, grade)
			-- Who plays at the server decides, or anybody if nobody does.
			if net.player() and from ~= net.player() then
				return
			end
			save.set("grade", math.clamp(math.floor(grade), 1, #plan.grades))
			game.load_level(if shift == "night" then "night" else "day")
		end,
	},
})

local show, together
local hosts, looked = false, 0

local function best(shift)
	local score = save.get("best_" .. shift, 0)
	if score == 0 then
		return "Not played yet"
	end
	local text = `Best: {score}`
	return if save.get("won_" .. shift, false) then text .. ", furnace saved" else text
end

local function shift_card(name, title, text, number)
	return ui.button {
		key = name, width = 430, padding = 26, radius = 12, border = 2, border_color = "#b8733370", focus = number == 1,
		background = { if number == 1 then "#7a3d1ccc" else "#23305acc", "#151010e0", 90 }, transition = 0.14,
		focused = { border_color = "#ffc98a", scale = 1.03 }, hover = { border_color = "#ffc98a", scale = 1.03 }, pressed = { scale = 0.99 },
		on_enter = function()
			audio.play("ui_move")
		end,
		on_press = function()
			audio.play("ui_press")
			if not hosts then
				entity:call("play", name, save.get("grade", 2))
			elseif not company.host(name) then
				ui.close("choose")
				together()
			end
		end,
		ui.column { gap = 8, grow = 1,
			ui.label { title, text_size = 34, weight = 800, color = panels.cream },
			ui.label { text, text_size = 21, color = "#d8c6aa", height = 60 },
			ui.label { best(name), text_size = 20, weight = 650, color = panels.ember } },
	}
end

local function choose()
	local grades = { gap = 10, justify = "center" }
	for index, grade in plan.grades do
		local on = save.get("grade", 2) == index
		table.insert(grades, panels.button(grade.title, function()
			save.set("grade", index)
			choose()
		end, {
			padding = { 24, 10 }, text_size = 23, background = if on then "#54dcec38" else "#ffffff10",
			border_color = if on then panels.steam else "#ffffff20",
		}))
	end
	local function back()
		audio.play("ui_back")
		ui.close("choose")
		if hosts then together() else show() end
	end
	ui.show("choose", ui.column {
		align = "center", justify = "center", background = "#0a0605a0", on_back = back,
		panels.sheet {
			gap = 22, align = "stretch",
			panels.heading(if hosts then "Which shift for all?" else "Which shift?"),
			ui.row { gap = 24,
				shift_card("day", "Evening shift", "Six waves. Good for a first day at the works.", 1),
				shift_card("night", "Night shift", "Seven waves, less light, and more of everything.", 2) },
			ui.row(grades),
			panels.button("Back", back),
		},
	}, { modal = true, layer = 20 })
end

function together()
	company.show(function()
		hosts = true
		choose()
	end, show)
end

function show()
	hosts = false
	local function entry(text, run, more)
		return panels.button(text, function()
			ui.close("title")
			run()
		end, more)
	end
	ui.show("title", ui.stack {
		ui.column { left = 0, top = 0, bottom = 0, width = "52%", background = { "#0a0605e8", "#0a060500", 0 } },
		ui.column { left = 110, top = 110, bottom = 80, width = 560, gap = 14, justify = "start",
			ui.image { "logo_texture", width = 620, height = 186, fit = "contain", enter = { opacity = 0, offset = { -30, 0 } }, transition = 0.5 },
			ui.label { "Keep the fire. Hold the walls.", text_size = 27, color = "#e8d2b0", margin = { 4, 0, 0, 34 } },
			entry("Play", choose, { focus = true, width = 380 }),
			entry("Play together", together, { width = 380 }),
			entry("How to play", function() panels.how(show) end, { width = 380 }),
			entry("Settings", function() panels.settings(function() end, show) end, { width = 380 }) },
		ui.label { "F10 closes the game", right = 50, bottom = 34, text_size = 20, color = "#ffffff80" },
	}, { modal = true })
end

function client_start()
	panels.set_buses()
	audio.set_param("danger", 0)
	audio.music("works", { fade = 1.5 })
	audio.play("yard_air")
	-- Whoever comes back from the others wants to know why.
	if company.news() then together() else show() end
end

on_reload = client_start

-- The camera goes slowly from side to side in front of the furnace.
function frame_update(dt)
	state.at += dt
	local a = 0.62 + 0.10 * math.sin(state.at * 0.11)
	local place = vector.create(math.sin(a) * 13.5, 2.5 + 0.4 * math.sin(state.at * 0.17), math.cos(a) * 13.5)
	entity.position = place
	entity:look_at(vector.create(-3.6, 3.9, 0))
	-- Games in the network come and go.
	looked -= dt
	if looked <= 0 and ui.is_open("company") then
		looked = 0.5
		together()
	end
end
