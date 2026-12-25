-- Looks and screens that the title and the game share.
local panels = {}

panels.ember, panels.cream, panels.steam = "#ff9b3d", "#f6e8d0", "#54dcec"
local dim = "#cdb99b"

-- Loudness from 0 to 1 for each part of the mixer, and how the player looks around.
local usual = { master = 0.8, music = 0.65, effects = 0.9, sense = 1, upside = false, help = 1 }

function panels.setting(name)
	return save.get(name, usual[name])
end

function panels.set_buses()
	audio.bus("master", panels.setting("master"), 0.1)
	audio.bus("music", panels.setting("music"), 0.1)
	audio.bus("effects", panels.setting("effects"), 0.1)
	audio.bus("interface", panels.setting("effects"), 0.1)
end

function panels.sheet(part)
	part.background = part.background or { "#241c17f4", "#120f0ef4", 90 }
	part.border, part.border_color = 2, "#b8733390"
	part.radius = 14
	part.padding = part.padding or 40
	part.gap = part.gap or 16
	part.shadow = { "#000000b0", 50, 0, 18 }
	part.enter = part.enter or { opacity = 0, scale = 0.95 }
	part.leave = { opacity = 0, scale = 0.97 }
	part.transition = 0.2
	part.color = panels.cream
	return ui.column(part)
end

function panels.heading(text, size)
	return ui.label { text, text_size = size or 50, weight = 800, color = panels.ember }
end

function panels.button(text, run, more)
	local part = {
		text,
		key = text,
		on_press = function()
			audio.play("ui_press")
			run()
		end,
		on_enter = function()
			audio.play("ui_move")
		end,
		background = "#ffffff10",
		border = 1,
		border_color = "#ffffff20",
		radius = 8,
		padding = { 28, 13 },
		justify = "center",
		text_size = 27,
		weight = 650,
		color = panels.cream,
		transition = 0.12,
		focused = { background = panels.ember, color = "#1c0f04", border_color = "#ffd9a8", offset = { 8, 0 } },
		hover = { background = panels.ember, color = "#1c0f04", border_color = "#ffd9a8", offset = { 8, 0 } },
		pressed = { background = "#e07f22", scale = 0.98 },
	}
	for name, value in more or {} do
		part[name] = value
	end
	return ui.button(part)
end

local function line(text, control)
	return ui.row { gap = 40, align = "center", justify = "between", ui.label { text, text_size = 25 }, control }
end

local function slider(name, low, high, changed)
	return ui.slider {
		key = name, width = 340, value = panels.setting(name), min = low, max = high, step = (high - low) / 20, accent = panels.ember,
		on_change = function(value)
			save.set(name, value)
			panels.set_buses()
			changed()
		end,
	}
end

local helps = { "Off", "A little", "A lot" }

-- Opens the settings. `changed` runs after each change, `closed` at the end.
function panels.settings(changed, closed)
	local function show()
		local help = panels.setting("help")
		local choices = { gap = 8 }
		for index, text in helps do
			local on = help == index - 1
			table.insert(choices, panels.button(text, function()
				save.set("help", index - 1)
				changed()
				show()
			end, {
				padding = { 18, 8 }, text_size = 22, key = "help" .. index,
				background = if on then "#54dcec38" else "#ffffff10",
				border_color = if on then panels.steam else "#ffffff20",
			}))
		end
		local function back()
			audio.play("ui_back")
			ui.close("settings")
			closed()
		end
		ui.show("settings", ui.column {
			align = "center", justify = "center", background = "#0a0605a8", on_back = back,
			panels.sheet {
				width = 860,
				panels.heading "Settings",
				ui.label { "SOUND", text_size = 19, weight = 700, color = panels.steam },
				line("Everything", slider("master", 0, 1, changed)),
				line("Music", slider("music", 0, 1, changed)),
				line("Works and machines", slider("effects", 0, 1, changed)),
				ui.label { "CONTROLS", text_size = 19, weight = 700, color = panels.steam, margin = { 0, 10, 0, 0 } },
				line("Speed of looking around", slider("sense", 0.3, 2.3, changed)),
				line("Up and down the other way", ui.toggle {
					key = "upside", on = panels.setting("upside"), accent = panels.ember,
					on_change = function(on)
						save.set("upside", on)
						changed()
					end,
				}),
				line("Help with aiming", ui.row(choices)),
				panels.button("Done", back, { margin = { 0, 14, 0, 0 } }),
			},
		}, { modal = true, layer = 30 })
	end
	show()
end

local function control(keys, pad, text)
	return ui.row { gap = 20, align = "center",
		ui.label { keys, width = 250, weight = 700, color = panels.ember, text_size = 23 },
		ui.label { pad, width = 200, weight = 600, color = panels.steam, text_size = 23 },
		ui.label { text, text_size = 23, grow = 1 } }
end

function panels.how(closed)
	local function back()
		audio.play("ui_back")
		ui.close("how")
		closed()
	end
	ui.show("how", ui.column {
		align = "center", justify = "center", background = "#0a0605a8", on_back = back,
		panels.sheet {
			width = 1180, gap = 10,
			panels.heading "How to keep a fire",
			ui.label { "Machines come for the furnace in waves. It falls when its iron is gone, and it cracks by itself when the fire is out.", text_size = 24, color = dim },
			ui.row { gap = 20, margin = { 0, 12, 0, 0 }, color = dim, ui.label { "Keyboard, mouse", width = 250, text_size = 18 }, ui.label { "Gamepad", width = 200, text_size = 18 } },
			control("W A S D", "Left stick", "Walk. Shift or L1 to run, Space or A to jump"),
			control("Mouse", "Right stick", "Look around"),
			control("Left button", "Right trigger", "Shoot rivets. Let the gun cool before it jams"),
			control("E", "X", "Take coal and feed the fire. Hold to mend walls, build and help up"),
			control("C", "Y", "Choose a card between two waves"),
			control("Escape", "Start", "Pause"),
			ui.label { "A hot fire makes rivets hit harder and steam guns shoot faster. Breakers have thick fronts: aim for the open fire at their back. A hole in a wall is a short way to the coal, for you and for them.", text_size = 23, color = dim, margin = { 0, 12, 0, 6 } },
			panels.button("Done", back),
		},
	}, { modal = true, layer = 30 })
end

function panels.time(seconds)
	return string.format("%d:%02d", seconds // 60, seconds % 60)
end

return panels
