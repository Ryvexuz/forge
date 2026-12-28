--!strict
-- The legs and the words of the old keeper. Where to go is up to the mind.
local state = persist({ stood = 0, says = "", until_when = 0 })

local WORDS = {
	"Five lamps, before it is dark.",
	"The headland is up the path behind my house.",
	"The map on the board shows all five.",
	"One is out at the end of the spit.",
	"Without the lamps she sails past us.",
}

function start()
	for _, place in world.find_all("place") do
		entity:set(place.name, place.position)
	end
end

local function say(words: string)
	state.says = words
	state.until_when = world.time() + 4
end

-- A task of the mind.
function advise()
	local rules = world.find("Evening")
	local lit = if rules then rules:get("lit") or 0 else 0
	local all = #world.find_all("flame")
	if lit == 0 then
		say(WORDS[1])
	elseif lit >= all then
		say("Look, there it comes.")
	elseif lit == all - 1 then
		say("Just one more.")
	else
		say(WORDS[1 + lit])
	end
end

function on_event(name: string, data: any)
	if name == "ferry_comes" then
		entity:set("ferry_comes", true)
	elseif name == "over" and data.won then
		entity:animate("wave")
		say("Good evening! Mind the step.")
	end
end

function fixed_update(dt: number)
	local velocity = entity.velocity
	local speed = math.sqrt(velocity.x ^ 2 + velocity.z ^ 2)
	entity:animate("speed", speed)
	state.stood = if speed < 0.12 then state.stood + dt else 0
	if state.stood > 5 then
		entity:animate("look")
		state.stood = -6
	end
end

-- Below, with the name, so that it is clear who speaks.
function frame_update(_dt: number)
	if world.time() < state.until_when and not ui.is_open("end") then
		ui.show("said", ui.column {
			through = true, align = "center", justify = "end", padding = { 0, 92 },
			ui.row {
				background = "#141a1eb8", radius = 6, padding = { 22, 12 }, gap = 14, align = "baseline",
				ui.label { "The keeper", text_size = 24, weight = 700, color = "#ffc56a" },
				ui.label { state.says, text_size = 27, weight = 500, color = "#fff3dc" },
			},
		})
	else
		ui.close("said")
	end
end
