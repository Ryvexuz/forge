--!strict
-- A display and a pause menu, to see what they look like.
local volume, name = 0.7, "Åsa"
local parts = { "Rubin", "Smaragd", "Σίδηρος", "Железо", "Gold", "Holz" }

local function heart(share: number)
	return ui.row({ width = 260, height = 22, radius = 11, padding = 3, background = "#0008",
		ui.row({ width = `{share * 100}%`, radius = 8, background = { "#ff5a4d", "#c8203a", 0 } }),
	})
end

local function display()
	ui.show("hud", ui.stack({ through = true,
		ui.column({ left = 32, bottom = 32, gap = 10,
			ui.label({ "Player ", { "Lv 7", color = "#ffc34d", weight = 700 }, text_size = 26, text_shadow = { "#000a", 4, 0, 2 } }),
			heart(0.64),
		}),
		ui.row({ right = 32, top = 32, gap = 12, align = "center", padding = { 18, 10 }, radius = 14, background = "#10141ccc",
			ui.image({ key = "gem", "gem", width = 40, height = 40 }),
			ui.label({ "128", text_size = 34, weight = 700 }),
		}),
	}))
	ui.show("door", ui.label({ "Locked", text_size = 24, padding = { 12, 6 }, radius = 8, background = "#000b" }),
		{ on = world.find("Door"), at = vector.create(0, 2, 0) })
end

local function menu()
	local items = {}
	for at, part in parts do
		items[at] = ui.button({ key = part, gap = 10, justify = "start", padding = { 12, 10 },
			ui.image({ "gem", width = 30, height = 30, accent = if at % 2 == 0 then "#ff8a70" else "#ffffff" }),
			ui.label({ part, text_size = 22 }),
			on_press = function() print(part) end,
		})
	end
	ui.show("pause", ui.column({ align = "center", justify = "center", background = "#05070ccc",
		ui.column({ width = 720, padding = 36, gap = 22, radius = 22, background = { "#1d2430f2", "#12161ff2" },
			border = 2, border_color = "#ffffff1c", shadow = { "#000c", 40, 0, 12 },
			enter = { scale = 0.94, opacity = 0 }, transition = 0.2,
			ui.label({ "Paused", text_size = 60, weight = 700, text_align = "center" }),
			ui.grid({ columns = 3, gap = 12, unpack(items) }),
			ui.row({ justify = "between", align = "center", ui.label("Volume"),
				ui.slider({ value = volume, width = 360, on_change = function(v: number) volume = v end }) }),
			ui.row({ justify = "between", align = "center", ui.label("Subtitles"), ui.toggle({ on = true }) }),
			ui.row({ justify = "between", align = "center", ui.label("Name"),
				ui.field({ text = name, width = 360, on_change = function(text: string) name = text end }) }),
			ui.row({ gap = 14, justify = "end", margin = { 0, 8, 0, 0 },
				ui.button({ "Quit", on_press = game.restart }),
				ui.button({ "Go on", focus = true, background = "#d9922b", hover = { background = "#f0a93e" },
					on_press = function() ui.close("pause") end }),
			}),
		}),
	}), { modal = true, layer = 10 })
end

client_start = display

function fixed_update()
	if input.pressed("pause") then
		menu()
	end
end
