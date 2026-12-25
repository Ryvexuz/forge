-- Hosting and joining: the screen of the title for it, and leaving a shift in any case.
local panels = require("./panels")
local company = {}

-- What the player typed, and what went wrong with it.
local typed, wrong = { address = "" }, nil

function company.name()
	local name = save.get("name", "")
	return if name == "" then nil else name
end

-- Lets three more in and begins a shift.
function company.host(shift)
	local ok, why = net.host({ level = shift, name = company.name(), players = 4 })
	wrong = why
	return ok
end

function company.leave(rules)
	if net.state() == "alone" then
		rules:call("leave")
	else
		net.leave()
	end
end

-- For those who should come, while this computer hosts.
function company.invitation()
	local address = net.address()
	return if address then `Others join at {address}` else nil
end

local function join(address)
	local ok, why = net.join(address, { name = company.name() })
	wrong = if ok then nil else why
end

-- What to tell the player about the line.
function company.news()
	local state, why = net.state()
	if state == "joining" then
		return "Knocking at the gate..."
	elseif wrong or why then
		return `That did not work: {wrong or why}`
	end
	return nil
end

local function field(key, hint, text, limit, change, done)
	return ui.field {
		key = key, hint = hint, text = text, limit = limit, grow = 1, padding = { 18, 11 }, text_size = 24, radius = 8,
		background = "#00000060", border = 1, border_color = "#ffffff30", focused = { border_color = panels.ember },
		on_change = change, on_submit = done,
	}
end

local function line(text, ...)
	return ui.row { gap = 18, align = "center", ui.label { text, width = 190, text_size = 24, color = "#d8c6aa" }, ... }
end

-- `host` runs when the player wants to host, `closed` when they go back. Shows itself anew while it is
-- open, because games come and go.
function company.show(host, closed)
	local function back()
		audio.play("ui_back")
		if net.state() == "joining" then
			net.leave()
		end
		wrong = nil
		ui.close("company")
		closed()
	end
	local list = { gap = 8, height = 190, align = "stretch" }
	for _, found in net.nearby() do
		local text = `{if found.name == "" then "A server" else found.name}: {found.level} shift, {found.players} of {found.most}`
		table.insert(list, panels.button(text, function()
			join(found.address)
		end, { key = found.address, padding = { 18, 9 }, text_size = 23 }))
	end
	if #list == 0 then
		table.insert(list, ui.label { "Nobody hosts a shift in your network right now.", text_size = 22, color = "#a8977c" })
	end
	ui.show("company", ui.column {
		align = "center", justify = "center", background = "#0a0605a8", on_back = back,
		panels.sheet {
			width = 900, align = "stretch",
			panels.heading "Play together",
			line("Your name", field("name", "Player", save.get("name", ""), 24, function(text)
				save.set("name", text)
			end)),
			panels.button("Host a shift", function()
				ui.close("company")
				host()
			end, { focus = true }),
			ui.label { "IN YOUR NETWORK", text_size = 19, weight = 700, color = panels.steam, margin = { 0, 8, 0, 0 } },
			ui.column(list),
			ui.label { "SOMEWHERE ELSE", text_size = 19, weight = 700, color = panels.steam },
			line("Address", field("address", "192.168.0.12", typed.address, 200, function(text)
				typed.address = text
			end, join), panels.button("Join", function()
				join(typed.address)
			end, { padding = { 26, 10 }, text_size = 24 })),
			ui.label { company.news() or " ", text_size = 22, height = 30, color = panels.ember },
			panels.button("Back", back),
		},
	}, { modal = true, layer = 20 })
end

return company
