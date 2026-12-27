--!strict
-- What the mind of a watchman cannot do by itself: moving the legs, catching, and a sign over the head.
local signs = { sees = "!", loses = "?", hears = "?" }

replicate({ sign = "all" })

function start()
	-- They go about around here.
	entity:set("post", entity.position)
end

-- A task of the mind.
function catch()
	local target = entity:get("target")
	if not target then
		return false
	end
	target:send("caught")
	return true
end

function on_event(name: string)
	local sign = signs[name]
	if sign then
		entity:set("sign", sign)
	elseif name == "forgets" then
		entity:set("sign", nil)
	elseif name == "over" then
		entity:use_mind(nil)
		entity:stop_walking()
	end
end

function fixed_update(dt: number)
	local velocity = entity.velocity
	local speed = math.sqrt(velocity.x ^ 2 + velocity.z ^ 2)
	entity:animate("speed", speed)
	-- Whoever stands for a while looks around.
	local stood = if speed < 0.15 then (entity:get("stood") or 0) + dt else 0
	if stood > 1.1 then
		entity:animate("look")
		stood = -5
	end
	entity:set("stood", stood)
end

function frame_update(_dt: number)
	local name = `sign {entity.id}`
	local sign = entity:get("sign")
	local x, y = world.on_screen(entity.position + vector.create(0, 2.15, 0))
	if sign and x and y then
		ui.text(name, sign, { x = x - 0.005, y = y - 0.03, size = 0.05, color = vector.create(1, 0.85, 0.3) })
	else
		ui.clear(name)
	end
end
