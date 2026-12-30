-- What the player at this computer sees and hears of the shift: gauges, cards, pause and the end.
local plan = require("./lib/plan")
local mates = require("./lib/mates")
local panels = require("./lib/panels")
local company = require("./lib/company")

local seen = {
	look = 0, says = {}, hurt = 0, hp = 100, danger = 0, wave = 0, cards = false, ended = false, strike = 0, strikes = 0,
	phase = "", tick = 99, warned = {}, jams = 0,
}

local function mine()
	for _, one in world.find_all("worker") do
		if net.is_mine(one) then
			return one
		end
	end
	return nil
end

local function say(text, seconds)
	table.insert(seen.says, { text = text, till = world.time() + (seconds or 3.5) })
	while #seen.says > 3 do
		table.remove(seen.says, 1)
	end
end

local function set_up()
	local worker = mine()
	if worker then
		worker:call("set_up", panels.setting("sense"), panels.setting("upside"), panels.setting("help"))
	end
end

-- Screens over the game

local pause

local function resume()
	ui.close("pause")
	game.pause(false)
end

function pause()
	local still = game.pause()
	local alone = #net.players() == 1
	ui.show("pause", ui.column {
		align = "center", justify = "center", background = "#0a0605a8", on_back = resume,
		panels.sheet {
			width = 520,
			panels.heading "Pause",
			not still and ui.label { if alone then "The machines do not wait." else "The others play on.", text_size = 22, color = "#cdb99b" },
			ui.label { company.invitation() or "", text_size = 22, color = panels.steam },
			panels.button("Go on", resume, { focus = true }),
			panels.button("Settings", function()
				ui.close("pause")
				panels.settings(set_up, pause)
			end),
			panels.button("How to play", function()
				ui.close("pause")
				panels.how(pause)
			end),
			alone and panels.button("Start again", function()
				mates.rules():call("again")
			end),
			panels.button("Leave the shift", function()
				company.leave(mates.rules())
			end),
		},
	}, { modal = true, layer = 10 })
end

-- Escape. In a menu it is the way back, and never gets here.
function on_quit()
	if seen.ended then
		company.leave(mates.rules())
	else
		pause()
	end
end

-- What to press, on the device that the player uses.
local function button(action)
	local control = input.controls(action)[1]
	return if control then control.label else "?"
end

local function cards()
	local names = mates.rules():get("cards")
	if not names then
		return
	end
	local row = { gap = 24, justify = "center" }
	for index, name in names do
		local card = plan.cards[name]
		table.insert(row, ui.button {
			key = name, width = 320, padding = 28, radius = 14, border = 2, focus = index == 1,
			border_color = if card.mine then "#54dcec70" else "#ff9b3d70", background = { "#2c221cf4", "#141010f4", 90 },
			transition = 0.14, enter = { opacity = 0, offset = { 0, 40 } },
			focused = { border_color = panels.cream, scale = 1.05 }, hover = { border_color = panels.cream, scale = 1.05 },
			on_enter = function()
				audio.play("ui_move")
			end,
			on_press = function()
				audio.play("ui_press")
				ui.close("cards")
				mates.rules():call("take", index)
			end,
			ui.column { gap = 12, align = "center", grow = 1,
				ui.image { card.icon .. "_texture", width = 120, height = 120, fit = "contain" },
				ui.label { card.title, text_size = 29, weight = 800, color = panels.cream },
				ui.label { card.text, text_size = 21, color = "#d8c6aa", text_align = "center", height = 84 },
				ui.label { if card.mine then "FOR YOU" else "FOR ALL", text_size = 17, weight = 700, color = if card.mine then panels.steam else panels.ember } },
		})
	end
	local function close()
		ui.close("cards")
	end
	ui.show("cards", ui.column {
		align = "center", justify = "center", gap = 26, background = "#0a060588", on_back = close,
		ui.label { "Choose one", text_size = 44, weight = 800, color = panels.ember, text_shadow = { "#000000c0", 8, 0, 3 } },
		ui.row(row),
		panels.button("Later", close, { padding = { 40, 11 }, text_size = 23 }),
	}, { modal = true, layer = 5 })
end

local function number(text, value)
	return ui.row { justify = "between", gap = 60, ui.label { text, text_size = 25, color = "#d8c6aa" }, ui.label { value, text_size = 27, weight = 750 } }
end

local function finish(rules)
	local won, shift = rules:get("won"), rules:get("shift")
	local score, before = math.floor(rules:get("score")), seen.best or save.get("best_" .. shift, 0)
	for _, name in { "cards", "pause", "settings", "how", "hud" } do
		ui.close(name)
	end
	audio.stop_music(1.2)
	audio.play(if won then "won" else "lost")
	ui.show("end", ui.column {
		align = "center", justify = "center", background = if won then { "#3a1c08a0", "#0a0605d0", 90 } else { "#0a0d18b0", "#050507e0", 90 },
		panels.sheet {
			width = 660, gap = 14, enter = { opacity = 0, scale = 0.9 },
			panels.heading(if won then "The furnace stands" else "The fire is out", 54),
			ui.label { if won then "The iron is poured, and the works go on." else `The machines got through in wave {rules:get("wave")} of {rules:get("waves")}.`, text_size = 24, color = "#d8c6aa", margin = { 0, 0, 0, 12 } },
			number("Waves held", `{if won then rules:get("wave") else rules:get("wave") - 1} of {rules:get("waves")}`),
			number("Machines scrapped", rules:get("kills")),
			number("By steam guns", rules:get("steam_kills")),
			number("Time", panels.time(rules:get("seconds"))),
			number("Iron left", `{math.max(0, math.ceil(rules:get("iron")))} of {rules:get("iron_most")}`),
			ui.row { height = 2, background = "#b8733370", margin = { 0, 6, 0, 6 } },
			ui.row { justify = "between", align = "center", ui.label { "Score", text_size = 32, weight = 700 }, ui.label { score, text_size = 46, weight = 800, color = panels.ember } },
			ui.label { if score > before then "Your best shift so far" else `Best: {before}`, text_size = 22, color = panels.steam, margin = { 0, 0, 0, 14 } },
			panels.button("Again", function()
				mates.rules():call("again")
			end, { focus = true }),
			panels.button("To the title", function()
				company.leave(mates.rules())
			end),
		},
	}, { modal = true, layer = 20 })
end

-- Gauges

local function bar(share, width, height, from, to, back)
	return ui.stack { width = width, height = height, radius = height / 2, background = back or "#000000a0", border = 2, border_color = "#00000060", clip = true,
		ui.row { left = 0, top = 0, bottom = 0, width = `{math.clamp(share, 0, 1) * 100}%`, background = { from, to, 90 }, transition = 0.2 } }
end

local function gauge(icon, text, share, width, from, to, note)
	return ui.row { gap = 12, align = "center",
		ui.image { icon, width = 38, height = 38 },
		ui.column { gap = 4,
			ui.row { justify = "between", ui.label { text, text_size = 19, weight = 700, color = "#e8d2b0" }, note and ui.label { note, text_size = 19, weight = 700, color = "#e8d2b0" } },
			bar(share, width, 18, from, to) } }
end

local function hud(rules, worker, now)
	local phase, heat, iron = rules:get("phase"), rules:get("heat"), rules:get("iron")
	local most, boss = rules:get("iron_most"), rules:get("boss")
	local plate = "#120d0bb8"
	local middle
	if phase == "rest" then
		local wave = rules:get("wave")
		middle = ui.column { align = "center", gap = 2, padding = { 34, 10 }, radius = 12, background = plate, border = 1, border_color = "#b8733360",
			ui.label { if wave == 0 then "The first wave comes in" else `Wave {wave} held. The next comes in`, text_size = 21, color = "#d8c6aa" },
			ui.label { panels.time(math.ceil(rules:get("clock"))), text_size = 42, weight = 800, color = panels.steam } }
	else
		middle = ui.column { align = "center", gap = 2, padding = { 34, 10 }, radius = 12, background = plate, border = 1, border_color = "#b8733360",
			ui.label { `Wave {rules:get("wave")} of {rules:get("waves")}`, text_size = 21, color = "#d8c6aa" },
			ui.label { `{rules:get("left")} machine{if rules:get("left") == 1 then "" else "s"}`, text_size = 34, weight = 800, color = panels.ember } }
	end
	local cold, low = heat < plan.cold, iron < most * 0.35
	local blink = now % 0.8 < 0.4
	local says = { gap = 6, align = "center", top = if boss then 210 else 150, left = 0, right = 0 }
	for _, one in seen.says do
		table.insert(says, ui.label { one.text, key = one.text, text_size = 28, weight = 700, color = panels.cream, outline = 3, outline_color = "#000000a0", enter = { opacity = 0, offset = { 0, -14 } }, leave = { opacity = 0 }, transition = 0.25 })
	end
	local hp, hp_most = worker:get("hp") or 0, worker:get("hp_most") or 100
	local gun, jammed = worker:get("gun") or 0, worker:get("jammed")
	local prompt, progress = worker:get("prompt") or "", worker:get("progress") or 0
	local poor = string.sub(prompt, 1, 1) == "!"
	if poor then
		prompt = string.sub(prompt, 2) .. " (not enough)"
	end
	local down, loaded = worker:get("down"), worker:get("loaded")
	local unspent = phase == "rest" and rules:get("cards") and (worker:get("chosen") or 0) < rules:get("wave")
	local hit = now < seen.strike
	-- The colours go when somebody is down.
	if down ~= seen.down then
		seen.down = down
		world.picture(if down then { saturation = 0.2, exposure = 0.7, vignette = 0.5 } else nil, 0.6)
	end
	ui.show("hud", ui.stack { through = true,
		-- Red edges after a blow, blue ones when the fire is nearly out.
		seen.hurt > 0.02 and ui.image { "edges_texture", key = "edges", left = 0, right = 0, top = 0, bottom = 0, fit = "fill", accent = "#ff2a10", opacity = math.min(0.9, seen.hurt), through = true },
		cold and ui.image { "edges_texture", key = "frost", left = 0, right = 0, top = 0, bottom = 0, fit = "fill", accent = "#3f7fd0", opacity = 0.45, through = true },
		ui.column { left = 44, top = 36, gap = 12, padding = 18, radius = 12, background = plate, border = 1, border_color = if (low or cold) and blink then "#ff4a2a" else "#b8733360",
			gauge("icon_shield_texture", "Furnace", iron / most, 330, if low then "#ff6a4a" else "#e9d5b4", if low then "#b32214" else "#a5835a", math.ceil(iron)),
			gauge("icon_flame_texture", if cold then "Fire: cold" elseif heat > plan.hot then "Fire: hot" else "Fire", heat / 100, 330, if cold then "#7fb4ff" else "#ffc45a", if cold then "#2f5fae" else "#f0601c", math.ceil(heat)) },
		ui.row { top = 30, left = 0, right = 0, justify = "center", middle },
		boss and ui.row { top = 128, left = 0, right = 0, justify = "center", key = "boss",
			ui.column { gap = 6, align = "center", padding = { 18, 10 }, margin = { 0, 6, 0, 0 }, radius = 12, background = plate, border = 1, border_color = "#b8733360", ui.label { "COLOSSUS", text_size = 20, weight = 800, color = "#ff8a6a" }, bar(boss, 620, 16, "#ff6a3a", "#a31a10") } },
		ui.column(says),
		-- Below: health, scrap and the gun
		ui.column { left = 44, bottom = 40, gap = 10, padding = 18, radius = 12, background = plate, border = 1, border_color = "#b8733360",
			gauge("icon_heart_texture", net.player_name(net.player() or 0) or "You", hp / hp_most, 300, if hp < 35 then "#ff5a3a" else "#7be0c0", if hp < 35 then "#a01a10" else "#2a8f80", math.ceil(hp)) },
		ui.row { right = 44, bottom = 40, gap = 26, padding = 18, radius = 12, background = plate, border = 1, border_color = "#b8733360", align = "center",
			ui.row { gap = 10, align = "center", ui.image { "icon_scrap_texture", width = 42, height = 42 }, ui.label { math.floor(rules:get("scrap")), text_size = 34, weight = 800, color = panels.cream } },
			gauge("icon_rivet_texture", if loaded then "Hands full" elseif jammed then "Too hot" else "Rivet gun", gun / 100, 230, if jammed then "#ff5a2a" else "#ffd08a", if jammed then "#c02010" else "#e0702a") },
		-- In the middle: where rivets go, and what E does
		not down and not loaded and ui.stack { left = "50%", top = "50%", key = "cross",
			ui.row { left = -2, top = -2, width = 4, height = 4, radius = 2, background = if hit then "#ff7a3a" else "#ffffffd0" },
			ui.row { left = -18 - gun * 0.12, top = -1, width = 9, height = 2, background = if hit then "#ff7a3a" else "#ffffffb0" },
			ui.row { left = 9 + gun * 0.12, top = -1, width = 9, height = 2, background = if hit then "#ff7a3a" else "#ffffffb0" },
			ui.row { left = -1, top = -18 - gun * 0.12, width = 2, height = 9, background = if hit then "#ff7a3a" else "#ffffffb0" },
			ui.row { left = -1, top = 9 + gun * 0.12, width = 2, height = 9, background = if hit then "#ff7a3a" else "#ffffffb0" } },
		down and ui.row { left = 0, right = 0, top = "42%", justify = "center", ui.label { "You are down. Hold on…", text_size = 40, weight = 800, color = "#ff8a6a", outline = 3, outline_color = "#000000b0" } },
		prompt ~= "" and ui.row { left = 0, right = 0, top = "61%", justify = "center", key = "prompt",
			ui.column { gap = 8, align = "center", padding = { 20, 10 }, radius = 10, background = plate,
				ui.row { gap = 12, align = "center",
					ui.label { button("use"), text_size = 22, weight = 800, color = "#1c0f04", background = if poor then "#8a7a6a" else panels.ember, padding = { 11, 3 }, radius = 6 },
					ui.label { prompt, text_size = 25, weight = 650, color = if poor then "#ff9a80" else panels.cream } },
				progress > 0 and bar(progress, 260, 9, "#8ff0ff", "#2fa8c0") } },
		unspent and ui.row { left = 0, right = 0, bottom = 48, justify = "center", key = "unspent",
			ui.row { gap = 12, align = "center", padding = { 20, 10 }, radius = 10, background = plate, border = 1, border_color = "#54dcec80",
				ui.label { button("cards"), text_size = 22, weight = 800, color = "#04181c", background = panels.steam, padding = { 10, 3 }, radius = 6 },
				ui.label { "Choose a card", text_size = 25, weight = 650 } } } })
end

-- A sign over the head of friends, and over the last machines of a wave, so that nobody has to search.
local function marks(rules)
	local few = rules:get("phase") == "fight" and rules:get("left") <= 3
	for _, one in if few then world.find_all("machine") else {} do
		ui.show("mark" .. one.id, ui.column { align = "center", through = true,
			ui.row { width = 16, height = 16, radius = 8, background = "#ff4a2a", border = 3, border_color = "#1a0a06" } }, { on = one, at = vector.create(0, (one:get("middle") or 1) + 1.1, 0), layer = -1 })
	end
	for _, one in world.find_all("worker") do
		local name = "mark" .. one.id
		if not net.is_mine(one) then
			ui.show(name, ui.column { align = "center", gap = 3, through = true,
				ui.label { net.player_name(net.owner(one) or 0) or "", text_size = 20, weight = 700, outline = 3, outline_color = "#000000b0", color = if one:get("down") then "#ff7a5a" else panels.cream },
				bar((one:get("hp") or 0) / (one:get("hp_most") or 100), 80, 8, "#7be0c0", "#2a8f80") }, { on = one, at = vector.create(0, 2.15, 0), layer = -1 })
		end
	end
end

local function listen(rules, dt)
	local phase = rules:get("phase")
	local wish = 0
	if phase == "fight" then
		wish = 0.35 + 0.018 * rules:get("left") + (if rules:get("boss") then 0.35 else 0)
		if rules:get("iron") < 0.4 * rules:get("iron_most") then
			wish += 0.25
		end
	end
	wish = math.min(1, wish)
	seen.danger += (wish - seen.danger) * math.min(1, dt * 0.8)
	audio.set_param("danger", seen.danger)
end

local function warn(name, on, text, sound)
	if on and not seen.warned[name] then
		say(text, 4)
		audio.play(sound or "warn")
	end
	seen.warned[name] = on
end

calls({
	-- The server tells everybody the result, and each computer keeps its own best.
	keep = {
		to = "all",
		args = { "string", "number", "boolean" },
		run = function(shift, score, won)
			seen.best = save.get("best_" .. shift, 0)
			if score > seen.best then
				save.set("best_" .. shift, score)
			end
			if won then
				save.set("won_" .. shift, true)
			end
		end,
	},
})

function client_start()
	panels.set_buses()
	audio.set_param("danger", 0)
	audio.music("works", { fade = 1 })
	audio.play("yard_air")
	say("Take coal from the heap in the west yard, and feed the fire", 7)
end

function frame_update(dt)
	local rules, worker = mates.rules(), mine()
	if not rules or not worker or not rules:get("phase") or not worker:get("hp") then
		return
	end
	local now = world.time()
	if rules:get("phase") == "over" then
		if not seen.ended then
			seen.ended = true
			finish(rules)
		end
		return
	end
	listen(rules, dt)
	seen.hurt = math.max(if worker:get("hp") < 30 then 0.35 else 0, seen.hurt - dt * 1.2)
	if worker:get("hp") < seen.hp - 0.5 then
		seen.hurt = math.min(1, seen.hurt + 0.5)
	end
	seen.hp = worker:get("hp")
	if worker:get("strikes") ~= seen.strikes then
		seen.strikes, seen.strike = worker:get("strikes"), now + 0.09
	end
	warn("cold", rules:get("heat") < plan.cold, "The fire is dying! Steam guns get weak, and the furnace cracks. Bring coal", "warn")
	warn("out", rules:get("heat") <= 2, "The fire is out! Steam guns stand still. Bring coal", "warn")
	warn("iron", rules:get("iron") < 0.35 * rules:get("iron_most"), "The furnace is breaking!", "warn")
	if worker:get("jammed") and not seen.warned.jammed then
		seen.jams += 1
		if seen.jams <= 2 then
			say("Too hot: let the gun cool")
		end
	end
	seen.warned.jammed = worker:get("jammed")
	if input.pressed("pause") then
		pause()
	elseif input.pressed("cards") and rules:get("phase") == "rest" and rules:get("cards") and (worker:get("chosen") or 0) < rules:get("wave") then
		cards()
	end
	if ui.is_open("cards") and rules:get("phase") ~= "rest" then
		ui.close("cards")
	end
	-- Twenty times a second is enough for gauges.
	seen.look -= dt
	if seen.look <= 0 then
		seen.look = 0.05
		while seen.says[1] and seen.says[1].till < now do
			table.remove(seen.says, 1)
		end
		hud(rules, worker, now)
		marks(rules)
	end
	-- The last seconds of a break can be heard.
	if rules:get("phase") == "rest" then
		local left = math.ceil(rules:get("clock"))
		if left < seen.tick and left <= 5 and left > 0 then
			audio.play("tick")
		end
		seen.tick = left
		local wave = rules:get("wave")
		if wave ~= seen.wave then
			seen.wave = wave
			if wave > 0 then
				say(`Wave {wave} held`)
				seen.open_at = now + 1.6
			end
		end
		if seen.open_at and now > seen.open_at then
			seen.open_at = nil
			if (worker:get("chosen") or 0) < wave and not ui.is_open("pause") then
				cards()
			end
		end
	elseif seen.phase ~= rules:get("phase") then
		say(`Wave {rules:get("wave")}`)
	end
	seen.phase = rules:get("phase")
end

function on_event(name, data)
	if name == "say" then
		say(data)
	end
end
