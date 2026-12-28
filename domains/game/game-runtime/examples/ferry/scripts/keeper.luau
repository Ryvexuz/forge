--!strict
-- The legs and the words of the old keeper. Where to go is up to the mind.
local state = persist({ stood = 0, says = "", until_when = 0 })

local WORDS = {
	"Five lamps, before it is dark.",
	"There is one out on the jetty.",
	"One is on the headland, behind my house.",
	"And one at the end of the spit.",
	"Without lamps the ferry goes by.",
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
		say("Good evening, captain.")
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

function frame_update(_dt: number)
	local x, y = world.on_screen(entity.position + vector.create(0, 2.05, 0))
	if x and y and world.time() < state.until_when then
		ui.text("keeper", state.says, { x = x - #state.says * 0.0062, y = y - 0.03, size = 0.03, color = vector.create(1, 0.94, 0.82) })
	else
		ui.clear("keeper")
	end
end
